/**
 * Add project's other ways in: New project, Clone from a connected host, Git URL and
 * Start without a project. The native host makes the folder under the projects root
 * (Settings › Projects) and checks names and URLs again (`project_create.rs`); every option
 * then ends in `addProjectFromPath`, the same checks as a typed folder path.
 *
 * The checks here only give feedback while typing. No path, URL or repository name is
 * logged or put in an event.
 */
import { normalizeAccounts, normalizeResources } from "../connectors/model";
import type { MessageKey } from "../i18n/catalog.en";
import { i18n } from "../i18n/i18n.svelte";
import type { ClonePhase, ProjectsRoot } from "../ipc/types";
import { daemon } from "../stores/daemon.svelte";
import { ui } from "../stores/ui.svelte";
import { addProjectFromPath, type AddProjectNotice } from "./add-project";

export type AddProjectOption = "folder" | "new" | "host" | "url";
export const ADD_PROJECT_OPTIONS: readonly AddProjectOption[] = ["folder", "new", "host", "url"];

/** The native host's refusals, shown in the UI's language. */
const ERROR_KEYS: Record<string, MessageKey> = {
  "PROJECT.NAME_EMPTY": "project.new.error.empty",
  "PROJECT.NAME_SEPARATOR": "project.new.error.separator",
  "PROJECT.NAME_DOTS": "project.new.error.dots",
  "PROJECT.NAME_RESERVED": "project.new.error.reserved",
  "PROJECT.NAME_INVALID": "project.new.error.invalid",
  "PROJECT.EXISTS": "project.new.error.exists",
  "PROJECT.ROOT_INVALID": "project.root.error.invalid",
  "PROJECT.ROOT_UNAVAILABLE": "project.root.error.unavailable",
  "PROJECT.URL_EMPTY": "project.url.error.empty",
  "PROJECT.URL_INVALID": "project.url.error.invalid",
  "PROJECT.URL_TRANSPORT": "project.url.error.transport",
  "PROJECT.URL_LOCAL": "project.url.error.local",
  "PROJECT.URL_CREDENTIALS": "project.url.error.credentials",
  "PROJECT.URL_NAME": "project.url.error.name",
  "GIT.NOT_FOUND": "project.git.error.notFound",
  "GIT.INIT_FAILED": "project.git.error.init",
  "GIT.AUTH": "project.git.error.auth",
  "GIT.REPO_NOT_FOUND": "project.git.error.repoNotFound",
  "GIT.NETWORK": "project.git.error.network",
  "GIT.CLONE_FAILED": "project.git.error.clone",
  "GIT.CLONE_CANCELLED": "project.clone.cancelled",
};

function errorCode(error: unknown): string {
  return error && typeof error === "object" && "code" in error ? String(error.code) : "";
}

/**
 * A host refusal in the UI's language. Anything else shows its own message, like a typed
 * path's refusal does (the native host never puts a path or URL in one).
 */
export function addProjectError(error: unknown): string {
  const key = ERROR_KEYS[errorCode(error)];
  if (key) return i18n.t(key);
  return error instanceof Error && error.message ? error.message : String(error);
}

export function isCancelled(error: unknown): boolean {
  return errorCode(error) === "GIT.CLONE_CANCELLED";
}

// ---------------------------------------------------------------------------
// Names and URLs (feedback while typing; the native host decides)
// ---------------------------------------------------------------------------

const RESERVED = /^(con|prn|aux|nul|conin\$|conout\$|com[1-9¹²³]|lpt[1-9¹²³])$/i;

/** Why a New project name can't be used, or null. */
export function projectNameError(raw: string): MessageKey | null {
  const name = raw.trim();
  if (!name) return "project.new.error.empty";
  if (/[/\\]/.test(name)) return "project.new.error.separator";
  if (name === "." || name.includes("..")) return "project.new.error.dots";
  const stem = (name.split(".")[0] ?? name).trimEnd();
  if (RESERVED.test(stem)) return "project.new.error.reserved";
  // eslint-disable-next-line no-control-regex
  if ([...name].length > 100 || /^[.-]/.test(name) || name.endsWith(".") || /[<>:"|?*\u0000-\u001f\u007f]/.test(name)) {
    return "project.new.error.invalid";
  }
  return null;
}

const HOST = /^[A-Za-z0-9_][A-Za-z0-9._-]*$/;
const USER = /^[A-Za-z0-9._~][A-Za-z0-9._~-]*$/;

function pathOk(path: string): boolean {
  const p = path.replace(/^\/+/, "");
  return p !== "" && !p.startsWith("-") && !p.split("/").includes("..") && !/\s/.test(p);
}

function nameFromPath(path: string): string | null {
  const last = path.replace(/\/+$/, "").split(/[/:]/).pop() ?? "";
  const name = last.endsWith(".git") ? last.slice(0, -4) : last;
  return projectNameError(name) ? null : name.trim();
}

export type GitUrlCheck = { ok: true; name: string } | { ok: false; error: MessageKey };

/** Accepts https and ssh (`ssh://` or `user@host:path`) Git URLs only. */
export function checkGitUrl(raw: string): GitUrlCheck {
  const url = raw.trim();
  const fail = (error: MessageKey): GitUrlCheck => ({ ok: false, error });
  if (!url) return fail("project.url.error.empty");
  // eslint-disable-next-line no-control-regex
  if (url.length > 2048 || /[\s\u0000-\u001f\u007f]/.test(url) || url.startsWith("-")) return fail("project.url.error.invalid");
  if (/^[A-Za-z0-9+.-]+::/.test(url)) return fail("project.url.error.transport");
  const scheme = /^([^:/]+):\/\//.exec(url)?.[1]?.toLowerCase();
  if (url.includes("://")) {
    if (scheme !== "https" && scheme !== "ssh") return fail("project.url.error.transport");
    let parsed: URL;
    try {
      parsed = new URL(url);
    } catch {
      return fail("project.url.error.invalid");
    }
    if (parsed.password || (scheme === "https" && parsed.username)) return fail("project.url.error.credentials");
    const host = parsed.hostname;
    if (!HOST.test(host) || (parsed.username && !USER.test(parsed.username)) || parsed.search || parsed.hash || !pathOk(parsed.pathname)) {
      return fail("project.url.error.invalid");
    }
    const name = nameFromPath(parsed.pathname);
    return name ? { ok: true, name } : fail("project.url.error.name");
  }
  const colon = url.indexOf(":");
  const left = colon < 0 ? "" : url.slice(0, colon);
  if (colon < 0 || /[/\\]/.test(left) || left.length === 1) return fail("project.url.error.local");
  const at = left.indexOf("@");
  const user = at < 0 ? null : left.slice(0, at);
  const host = at < 0 ? left : left.slice(at + 1);
  const path = url.slice(colon + 1);
  if (!HOST.test(host) || (user !== null && !USER.test(user)) || !pathOk(path)) return fail("project.url.error.invalid");
  const name = nameFromPath(path);
  return name ? { ok: true, name } : fail("project.url.error.name");
}

// ---------------------------------------------------------------------------
// Projects root
// ---------------------------------------------------------------------------

export function readProjectsRoot(): Promise<ProjectsRoot> {
  return daemon.request("projects_root_get", {});
}

/** Saves a typed root, or goes back to the default (`null`). */
export function setProjectsRoot(path: string | null): Promise<ProjectsRoot> {
  return daemon.request("projects_root_set", { path });
}

export function pickProjectsRoot(): Promise<ProjectsRoot | null> {
  return daemon.request("projects_root_pick", {});
}

// ---------------------------------------------------------------------------
// New project, clone, no project
// ---------------------------------------------------------------------------

/** Makes `<root>/<name>`, runs `git init`, then adds it like a typed folder. */
export async function createNewProject(name: string): Promise<AddProjectNotice | undefined> {
  let path: string;
  try {
    ({ path } = await daemon.request("project_create", { name }));
  } catch (error) {
    return { level: "error", message: addProjectError(error) };
  }
  return addProjectFromPath(path);
}

/** Clones a Git URL into `<root>/<name>`, then adds it like a typed folder. */
export async function cloneIntoProjects(url: string, requestId: string): Promise<AddProjectNotice | undefined> {
  let path: string;
  try {
    ({ path } = await daemon.request("project_clone", { url, requestId }));
  } catch (error) {
    return isCancelled(error) ? { level: "info", message: i18n.t("project.clone.cancelled") } : { level: "error", message: addProjectError(error) };
  } finally {
    cloneProgress.clear(requestId);
  }
  return addProjectFromPath(path);
}

export function cancelClone(requestId: string): Promise<boolean> {
  return daemon.request("project_clone_cancel", { requestId });
}

/** Opens the scratch thread: a thread with no project folder. */
export function startWithoutProject(): boolean {
  const scratch = daemon.scratch;
  if (!scratch) return false;
  daemon.selectProject(scratch.id);
  ui.closeView();
  return true;
}

// ---------------------------------------------------------------------------
// Clone from a connected host
// ---------------------------------------------------------------------------

export interface CloneHost {
  accountId: string;
  kind: "github" | "gitlab";
  host: string;
  /** "GitHub · octocat" — shown in the host selector. */
  label: string;
}

const DEFAULT_HOSTS = { github: "github.com", gitlab: "gitlab.com" } as const;

/** The GitHub and GitLab accounts connected in Settings › Connectors. */
export async function listCloneHosts(): Promise<CloneHost[]> {
  const accounts = normalizeAccounts(await daemon.call({ op: "connector_account_list" }));
  return accounts.flatMap((a) => {
    if ((a.kind !== "github" && a.kind !== "gitlab") || a.status !== "active") return [];
    const host = (a.host || DEFAULT_HOSTS[a.kind]).toLowerCase();
    const site = a.kind === "github" ? "GitHub" : "GitLab";
    const where = host === DEFAULT_HOSTS[a.kind] ? site : `${site} (${host})`;
    return [{ accountId: a.id, kind: a.kind, host, label: a.login ? `${where} · ${a.login}` : where }];
  });
}

/** The account's repositories (`owner/name`), most recently updated first. */
export async function listHostRepos(accountId: string): Promise<string[]> {
  const resources = normalizeResources(await daemon.call({ op: "connector_account_resources", account_id: accountId }));
  return resources.flatMap((r) => (r.kind === "repo" && r.id.startsWith("repo:") ? [r.id.slice(5)] : []));
}

export function filterRepos(repos: readonly string[], query: string): string[] {
  const q = query.trim().toLowerCase();
  return q ? repos.filter((r) => r.toLowerCase().includes(q)) : [...repos];
}

/** The https clone URL of a host's repository; git uses the person's own sign-in for it. */
export function repoCloneUrl(host: string, repo: string): string {
  return `https://${host}/${repo}.git`;
}

// ---------------------------------------------------------------------------
// Clone progress (from `shell.clone_progress` events)
// ---------------------------------------------------------------------------

export interface CloneProgress {
  phase: ClonePhase;
  percent: number | null;
}

class CloneProgressStore {
  byRequest = $state<Record<string, CloneProgress>>({});

  update(requestId: string, phase: ClonePhase, percent: number | null): void {
    this.byRequest[requestId] = { phase, percent };
  }

  clear(requestId: string): void {
    delete this.byRequest[requestId];
  }
}

export const cloneProgress = new CloneProgressStore();

// ---------------------------------------------------------------------------
// The Add project dialog (sidebar and command palette)
// ---------------------------------------------------------------------------

class AddProjectDialogState {
  open = $state(false);
  option = $state<AddProjectOption>("folder");
}

export const addProjectDialog = new AddProjectDialogState();

export function openAddProject(option: AddProjectOption = "folder"): void {
  addProjectDialog.option = option;
  addProjectDialog.open = true;
}
