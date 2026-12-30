// Projects are the files `projects/<slug>.json`; the machines read them like any other file.
import { flag, filled, integer, object, oneOf, optional, string, strings, type Fields } from "./check";
import { blobBytes, prefixEnd } from "./files";
import { bad } from "./http";
import type { Sql } from "./sql";
import type { Project, RestSettings, RestWindow } from "./types";

export const PROJECT_SLUG = /^[a-z0-9-]{1,40}$/;
const REPO = /^[a-z0-9_.-]+\/[a-z0-9_.-]+$/;
const CLOCK = /^([01]\d|2[0-3]):[0-5]\d$/;

export const projectPath = (slug: string) => `projects/${slug}.json`;

function restWindow(value: unknown): RestWindow {
  const o = object(value, "a rest window");
  const days = o.days === undefined ? [] : o.days;
  if (!Array.isArray(days)) throw bad("days must be a list");
  const start = string(o.start, "start");
  const end = string(o.end, "end");
  if (!CLOCK.test(start) || !CLOCK.test(end)) throw bad("a rest window is from HH:MM to HH:MM");
  return { days: days.map((day) => integer(day, "a day", 1, 1, 7)), start, end };
}

function restSettings(value: unknown): RestSettings {
  const o = object(value, "rest");
  const except = o.except === undefined ? {} : object(o.except, "rest.except");
  let manual: RestSettings["manual"] = null;
  if (o.manual !== undefined && o.manual !== null) {
    const m = object(o.manual, "rest.manual");
    manual = { mode: oneOf(m.mode, ["rest", "work"] as const, "rest.manual.mode"), until: filled(m.until, "until") };
  }
  if (o.windows !== undefined && !Array.isArray(o.windows)) throw bad("rest.windows must be a list");
  return {
    enabled: flag(o.enabled, "rest.enabled", true),
    windows: Array.isArray(o.windows) ? o.windows.map(restWindow) : [{ days: [], start: "23:00", end: "09:00" }],
    except: {
      owner_urgent: flag(except.owner_urgent, "owner_urgent", true),
      chat: flag(except.chat, "chat", true),
      webhook_urgent: flag(except.webhook_urgent, "webhook_urgent"),
    },
    manual,
  };
}

/** A project as written, missing fields at their defaults and repositories lowercase. */
export function parseProject(value: unknown, slug: string, now: number): Project {
  const o: Fields = object(value, "the project");
  if (!PROJECT_SLUG.test(slug)) throw bad("a slug is up to 40 of a-z, 0-9 and -");
  if (o.slug !== undefined && o.slug !== slug) throw bad("a slug never changes");
  const repos = strings(o.repos, "repos").map((repo) => repo.trim().toLowerCase());
  const wrong = repos.find((repo) => !REPO.test(repo));
  if (wrong !== undefined) throw bad(`a repository is owner/name, not "${wrong}"`);
  const folders = o.folders === undefined ? {} : object(o.folders, "folders");
  for (const folder of Object.values(folders)) string(folder, "a folder");
  const policy = o.webhooks === undefined ? {} : object(o.webhooks, "webhooks");
  const project: Project = {
    slug,
    name: filled(o.name, "name"),
    goal: o.goal === undefined ? "" : string(o.goal, "goal"),
    color: integer(o.color, "color", 0, 0, 5),
    repos: [...new Set(repos)],
    folders: folders as Record<string, string>,
    runtimes: strings(o.runtimes, "runtimes"),
    checks: strings(o.checks, "checks"),
    webhooks: {
      enabled: flag(policy.enabled, "webhooks.enabled", true),
      issues: flag(policy.issues, "webhooks.issues", true),
      reviews: flag(policy.reviews, "webhooks.reviews"),
      follow_ups: flag(policy.follow_ups, "webhooks.follow_ups", true),
      ci: flag(policy.ci, "webhooks.ci", true),
      labels: strings(policy.labels, "webhooks.labels"),
      public: oneOf(policy.public, ["ignore", "propose", "run"] as const, "webhooks.public", "propose"),
    },
    order: integer(o.order, "order", 0, -0x8000_0000, 0x7fff_ffff),
    archived: flag(o.archived, "archived"),
    created: optional(o.created, "created") ?? new Date(now).toISOString(),
  };
  const member = optional(o.member, "member");
  if (member !== null) project.member = member;
  if (o.rest !== undefined && o.rest !== null) project.rest = restSettings(o.rest);
  if (o.max_parallel !== undefined && o.max_parallel !== null)
    project.max_parallel = integer(o.max_parallel, "max_parallel", 0);
  return project;
}

/** Every project, in the sidebar's order. A file that is not a project is left out. */
export function loadProjects(sql: Sql, now: number): Project[] {
  const prefix = "projects/";
  const projects: Project[] = [];
  const rows = sql
    .exec(
      "SELECT path, content FROM files INDEXED BY files_live WHERE deleted = 0 AND path >= ? AND path < ?",
      prefix,
      prefixEnd(prefix),
    )
    .toArray();
  for (const row of rows) {
    const slug = (row.path as string).slice(prefix.length, -".json".length);
    try {
      projects.push(parseProject(JSON.parse(new TextDecoder().decode(blobBytes(row.content))), slug, now));
    } catch (error) {
      console.error(`${row.path}: ${error}`);
    }
  }
  return projects.sort((a, b) => a.order - b.order || a.created.localeCompare(b.created));
}
