// What of a webhook the hub keeps. Nothing here touches storage.
import { isObject, type Fields } from "./check";
import type { Project } from "./types";

export const TEXT_LIMIT = 64 * 1024;

const CUT_NOTE = "\n\n[cut: the text was longer than 64 KB]";
const MARKER = "<!-- niuma:";

/** The routing table of docs/architecture.md, by event and action. */
const ROUTES = new Map<string, readonly string[]>([
  ["issues", ["opened", "reopened", "labeled", "closed"]],
  ["issue_comment", ["created"]],
  ["pull_request_review", ["submitted"]],
  ["pull_request_review_comment", ["created"]],
  ["pull_request", ["opened", "reopened", "ready_for_review", "closed"]],
  ["workflow_run", ["completed"]],
]);

export interface Routed {
  /** GitHub's event and action, `issues.opened`. */
  event: string;
  repo: string;
  payload: Fields;
}

function obj(value: unknown): Fields | undefined {
  return isObject(value) ? value : undefined;
}

export function parseJson(text: string): { value: unknown } | null {
  try {
    return { value: JSON.parse(text) };
  } catch {
    return null;
  }
}

export function hasMarker(text: unknown): boolean {
  return typeof text === "string" && text.includes(MARKER);
}

export function cut(text: string): string {
  // A UTF-16 unit takes at most three bytes of UTF-8, so short texts need no encoding.
  if (text.length * 3 <= TEXT_LIMIT) return text;
  // encodeInto stops before a character that does not fit whole.
  const { read } = new TextEncoder().encodeInto(text, new Uint8Array(TEXT_LIMIT));
  return read === text.length ? text : text.slice(0, read) + CUT_NOTE;
}

/** `null` when the body is longer than `limit`, whatever Content-Length said. */
export async function readBody(request: Request, limit: number): Promise<Uint8Array | null> {
  if (Number(request.headers.get("content-length")) > limit) return null;
  if (!request.body) return new Uint8Array();
  const reader = (request.body as ReadableStream<Uint8Array>).getReader();
  const chunks: Uint8Array[] = [];
  let length = 0;
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    length += value.byteLength;
    if (length > limit) {
      await reader.cancel();
      return null;
    }
    chunks.push(value);
  }
  if (chunks.length === 1) return chunks[0]!;
  const body = new Uint8Array(length);
  let at = 0;
  for (const chunk of chunks) {
    body.set(chunk, at);
    at += chunk.byteLength;
  }
  return body;
}

/** What of a GitHub or Forgejo event to store, or `null` to ignore it. */
export function route(name: string, raw: unknown, projects: Project[]): Routed | null {
  const received = obj(raw);
  if (!received) return null;
  const { event, payload } = asGitHub(name, received);
  const action = payload.action;
  if (typeof action !== "string" || !ROUTES.get(event)?.includes(action)) return null;
  const repo = obj(payload.repository)?.full_name;
  if (typeof repo !== "string") return null;
  const wanted = repo.toLowerCase();
  const project = projects.find(
    (p) => !p.archived && p.webhooks.enabled && p.repos.some((r) => r.toLowerCase() === wanted),
  );
  if (!project) return null;
  if (event === "issues" && action === "labeled" && !labelWanted(payload, project.webhooks.labels)) return null;
  // CI results come from bots and quote the team's commits; both are wanted.
  if (event !== "workflow_run") {
    if (obj(payload.sender)?.type === "Bot") return null;
    // Closing is not the author's words: the team's own pull request must still close its task.
    if (action !== "closed" && ownWords(event, payload)) return null;
  }
  return { event: `${event}.${action}`, repo, payload: trim(payload) };
}

/** Forgejo and Gitea name and shape a few events their own way. */
function asGitHub(name: string, payload: Fields): { event: string; payload: Fields } {
  if (name === "action_run_failure" || name === "action_run_success" || name === "action_run_recover") {
    return { event: "workflow_run", payload: actionRun(name, payload) };
  }
  if (payload.action === "reviewed") {
    const review = obj(payload.review);
    const kind = typeof review?.type === "string" ? review.type : name;
    const state = kind.includes("approved") ? "approved" : kind.includes("rejected") ? "changes_requested" : "commented";
    return {
      event: "pull_request_review",
      payload: { ...payload, action: "submitted", review: { body: review?.content, state, user: payload.sender } },
    };
  }
  // In Forgejo's `X-*-Event-Type` words this is a comment in the thread of a pull request.
  if (name === "pull_request_comment") return { event: "issue_comment", payload };
  const event = name === "issue_label" ? "issues" : name;
  return { event, payload: payload.action === "label_updated" ? { ...payload, action: "labeled" } : payload };
}

function actionRun(name: string, payload: Fields): Fields {
  const run = obj(payload.run) ?? {};
  // `prettyref` of a pull request's run is `#12`; the branch is only in the event that triggered it.
  const trigger = typeof run.event_payload === "string" ? obj(parseJson(run.event_payload)?.value) : undefined;
  const pull = obj(trigger?.pull_request);
  return {
    action: "completed",
    repository: run.repository,
    sender: run.trigger_user,
    workflow_run: {
      id: run.id,
      name: run.workflow_id,
      conclusion: name === "action_run_failure" ? "failure" : "success",
      head_branch: obj(pull?.head)?.ref ?? run.prettyref,
      head_sha: run.commit_sha,
      html_url: run.html_url,
      event: run.trigger_event,
      pull_requests: pull ? [pull] : [],
    },
  };
}

function labelWanted(payload: Fields, filter: string[]): boolean {
  const wanted = new Set(filter.map((label) => label.toLowerCase()));
  // Forgejo does not say which label was added, so any label of the issue counts there.
  const added = obj(payload.label);
  const labels = added ? [added] : obj(payload.issue)?.labels;
  return (
    Array.isArray(labels) &&
    labels.some((label) => {
      const name = obj(label)?.name;
      return typeof name === "string" && wanted.has(name.toLowerCase());
    })
  );
}

/** Whether the text this event is about was written by the team. */
function ownWords(event: string, payload: Fields): boolean {
  if (event === "issue_comment" || event === "pull_request_review_comment") return hasMarker(obj(payload.comment)?.body);
  if (event === "pull_request_review") return hasMarker(obj(payload.review)?.body);
  const thread = obj(event === "issues" ? payload.issue : payload.pull_request);
  return hasMarker(thread?.body) || hasMarker(thread?.title);
}

function trim(payload: Fields): Fields {
  return {
    action: payload.action,
    repository: pick(payload.repository, ["full_name", "default_branch"]),
    sender: user(payload.sender),
    label: pick(payload.label, ["name"]),
    issue: thread(payload.issue),
    pull_request: thread(payload.pull_request),
    comment: words(payload.comment),
    review: words(payload.review),
    workflow_run: workflowRun(payload.workflow_run),
  };
}

/** The scalar fields of `source` named in `keys`, texts cut. */
function pick(source: unknown, keys: readonly string[]): Fields | undefined {
  const from = obj(source);
  if (!from) return undefined;
  const to: Fields = {};
  for (const key of keys) {
    const value = from[key];
    if (typeof value === "string") to[key] = cut(value);
    else if (typeof value === "number" || typeof value === "boolean" || value === null) to[key] = value;
  }
  return to;
}

function user(source: unknown): Fields | undefined {
  return pick(source, ["login", "type"]);
}

function branch(source: unknown): Fields | undefined {
  const to = pick(source, ["ref", "sha"]);
  if (to) to.repo = pick(obj(source)?.repo, ["full_name"]);
  return to;
}

/** An issue or a pull request. */
function thread(source: unknown): Fields | undefined {
  const to = pick(source, ["number", "title", "body", "state", "author_association", "html_url", "draft", "merged"]);
  const from = obj(source);
  if (!to || !from) return undefined;
  to.user = user(from.user);
  to.labels = Array.isArray(from.labels) ? from.labels.map((label) => pick(label, ["name"])) : undefined;
  to.head = branch(from.head);
  to.base = branch(from.base);
  // Its presence tells a comment on a pull request from one on an issue.
  to.pull_request = pick(from.pull_request, ["html_url"]);
  return to;
}

/** A comment or a review. */
function words(source: unknown): Fields | undefined {
  const to = pick(source, ["body", "id", "author_association", "path", "line", "html_url", "state"]);
  if (to) to.user = user(obj(source)?.user);
  return to;
}

function workflowRun(source: unknown): Fields | undefined {
  const keys = ["id", "name", "conclusion", "head_branch", "head_sha", "html_url", "event", "run_attempt"];
  const to = pick(source, keys);
  const from = obj(source);
  if (!to || !from) return undefined;
  to.pull_requests = Array.isArray(from.pull_requests)
    ? from.pull_requests.map((item) => {
        const pull = pick(item, ["number"]);
        if (pull) {
          pull.head = branch(obj(item)?.head);
          pull.base = branch(obj(item)?.base);
        }
        return pull;
      })
    : undefined;
  // A fork's branch may be named like the default branch.
  to.head_repository = pick(from.head_repository, ["full_name"]);
  return to;
}
