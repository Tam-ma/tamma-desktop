/**
 * Add project's other ways in: New project, Clone from a connected host, Git URL and
 * Start without a project. Each runs on an Add project target (`add-project-target`; today
 * only this computer, whose native host makes the folder under the projects root and checks
 * names and URLs again in `project_create.rs`). Every option then ends in the target's
 * `addFolder` (`addProjectFromPath`), the same checks as a typed folder path.
 *
 * The checks here only give feedback while typing. No path, URL or repository name is
 * logged or put in an event.
 */
import type { MessageKey } from "../i18n/catalog.en";
import { i18n } from "../i18n/i18n.svelte";
import type { ClonePhase } from "../ipc/types";
import { daemon } from "../stores/daemon.svelte";
import { ui } from "../stores/ui.svelte";
import { missingToolNoticeAction, type AddProjectNotice } from "./add-project";
import { THIS_COMPUTER, thisComputer, type AddProjectTarget } from "./add-project-target.svelte";
import { missingToolFromError, type SystemToolId } from "../tools/install-links";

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
  "PROJECT.PATH_EMPTY": "project.path.empty",
  "PROJECT.PATH_RELATIVE": "project.path.relative",
  "PROJECT.PATH_INVALID": "project.path.invalid",
  // `git init` ("Make it a Git repo"): Tamma's refusals.
  "PROJECT.ALREADY_GIT": "project.git.error.already",
  "PROJECT.INSIDE_REPOSITORY": "project.git.error.insideRepo",
  "PROJECT.GIT_INIT_FAILED": "project.git.error.init",
  "PROJECT.FOLDER_REFUSED": "project.add.folderRefused",
  "PROJECT.GIT_UNREADABLE": "project.add.gitUnreadable",
  "GIT.CLONE_TIMEOUT": "project.git.error.timeout",
  "GIT.NOT_FOUND": "project.git.error.notFound",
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

/** Schemes that, typed with one slash (`https:/host/…`), would otherwise read as an scp host. */
const URL_SCHEMES = new Set(["https", "http", "ssh", "git", "file", "ftp", "ftps", "ext", "fd"]);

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
  if (url.length > 2048 || /[\s\u0000-\u001f\u007f-\u009f]/.test(url) || url.startsWith("-")) return fail("project.url.error.invalid");
  // git doesn't read `\` as a separator, but URL parsers do: `https://github.com\@evil/…`
  // would pass as github.com and connect to evil. A drive or share path is a folder.
  if (url.includes("\\")) return fail(/^[A-Za-z]:/.test(url) || url.startsWith("\\\\") ? "project.url.error.local" : "project.url.error.invalid");
  if (/^[A-Za-z0-9+.-]+::/.test(url)) return fail("project.url.error.transport");
  const scheme = /^([^:/]+):\/\//.exec(url)?.[1]?.toLowerCase();
  if (url.includes("://")) {
    if (scheme !== "https" && scheme !== "ssh") return fail("project.url.error.transport");
    // The authority as typed: ASCII only, no @ for https (a user name there is a token), at
    // most one for ssh, and the parsed host and user must be exactly the typed ones.
    const authority = url.slice(url.indexOf("://") + 3).split("/")[0] ?? "";
    // eslint-disable-next-line no-control-regex
    if (!/^[\x00-\x7f]*$/.test(authority) || !/^[\x00-\x7f]*$/.test(scheme ?? "")) return fail("project.url.error.invalid");
    const ats = authority.split("@").length - 1;
    if (scheme === "https" && ats > 0) return fail("project.url.error.credentials");
    if (ats > 1) return fail("project.url.error.invalid");
    const at = authority.indexOf("@");
    const rawUser = at < 0 ? "" : authority.slice(0, at);
    if (rawUser.includes(":")) return fail("project.url.error.credentials");
    const hostPort = authority.slice(at + 1);
    const rawHost = /^(.*):\d*$/.exec(hostPort)?.[1] ?? hostPort;
    let parsed: URL;
    try {
      parsed = new URL(url);
    } catch {
      return fail("project.url.error.invalid");
    }
    if (parsed.password) return fail("project.url.error.credentials");
    // `new URL` drops an empty query or fragment (a trailing `?` or `#`); git wouldn't.
    if (/[?#]/.test(url)) return fail("project.url.error.invalid");
    const host = parsed.hostname;
    if (!HOST.test(host) || host.toLowerCase() !== rawHost.toLowerCase() || parsed.username !== rawUser
      || (parsed.username && !USER.test(parsed.username)) || parsed.search || parsed.hash || !pathOk(parsed.pathname)) {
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
  // `https:/host/…` or `file:/x` (one slash) isn't a host named `https` or `file`.
  if (URL_SCHEMES.has(host.toLowerCase())) return fail("project.url.error.transport");
  if (!HOST.test(host) || (user !== null && !USER.test(user)) || !pathOk(path)) return fail("project.url.error.invalid");
  const name = nameFromPath(path);
  return name ? { ok: true, name } : fail("project.url.error.name");
}

// ---------------------------------------------------------------------------
// New project, clone, no project (each runs on an Add project target)
// ---------------------------------------------------------------------------

/** How a New project or clone ended. Only `added` closes the dialog and clears the input. */
export type AddOutcome =
  | { kind: "added"; notice?: AddProjectNotice }
  | { kind: "cancelled" }
  | { kind: "error"; message: string; missingTool?: SystemToolId };

/** Registers the folder the target just made; a refusal says the folder is there but not added. */
async function addMade(target: AddProjectTarget, path: string, git = false): Promise<AddOutcome> {
  const { added, projectId, notice } = await target.addFolder(path);
  if (!added) {
    const reason = notice?.message ?? i18n.t("project.add.notConnected");
    return {
      kind: "error",
      message: i18n.t("project.add.madeNotAdded", { path, reason }),
      ...(notice?.missingTool ? { missingTool: notice.missingTool } : {}),
    };
  }
  if (git && projectId) {
    // The person asked for a Git repository: `git init` in the folder just added. A refusal
    // leaves the project added (as a folder without Git) and says why.
    try {
      const warning = await target.initGit(projectId);
      if (warning) return { kind: "added", notice: { level: "info", message: warning } };
    } catch (error) {
      const reason = addProjectError(error);
      const missingTool = missingToolFromError(error) ?? undefined;
      const action = missingTool ? missingToolNoticeAction(missingTool) : undefined;
      return {
        kind: "added",
        notice: {
          level: "error",
          message: i18n.t("project.git.init.addedWithoutGit", { reason }),
          ...(missingTool ? { missingTool } : {}),
          ...(action ? { action } : {}),
        },
      };
    }
  }
  return notice ? { kind: "added", notice } : { kind: "added" };
}

/** What New project makes besides the folder. */
export interface NewProjectOptions {
  /** "Make it a Git repo": `git init` in the new folder once it is added. Off unless chosen. */
  git?: boolean;
}

/**
 * Makes the plain empty folder `<root>/<name>` on the target, then adds it like a typed folder.
 * Only with `git` (the person's choice) is it then made a Git repository.
 */
export async function createNewProject(name: string, target: AddProjectTarget = thisComputer, options: NewProjectOptions = {}): Promise<AddOutcome> {
  let path: string;
  try {
    ({ path } = await target.create(name));
  } catch (error) {
    const missingTool = missingToolFromError(error) ?? undefined;
    return { kind: "error", message: addProjectError(error), ...(missingTool ? { missingTool } : {}) };
  }
  return addMade(target, path, options.git === true);
}

/** Clones a Git URL into `<root>/<name>` on the target, then adds it like a typed folder. */
export async function cloneIntoProjects(url: string, requestId: string, target: AddProjectTarget = thisComputer): Promise<AddOutcome> {
  let path: string;
  try {
    ({ path } = await target.clone(url, requestId));
  } catch (error) {
    if (isCancelled(error)) return { kind: "cancelled" };
    const missingTool = missingToolFromError(error) ?? undefined;
    return { kind: "error", message: addProjectError(error), ...(missingTool ? { missingTool } : {}) };
  } finally {
    cloneProgress.clear(requestId);
  }
  return addMade(target, path);
}

/** Opens the scratch thread: a thread with no project folder. */
export function startWithoutProject(): boolean {
  const scratch = daemon.scratch;
  if (!scratch) return false;
  daemon.selectProject(scratch.id);
  ui.closeView();
  return true;
}

export function filterRepos(repos: readonly string[], query: string): string[] {
  const q = query.trim().toLowerCase();
  return q ? repos.filter((r) => r.toLowerCase().includes(q)) : [...repos];
}

/** The https clone URL of a host's repository; git uses the target's own sign-in for it. */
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
  /** The computer the dialog starts on (this one unless a caller picks another). */
  target = $state<string>(THIS_COMPUTER);
}

export const addProjectDialog = new AddProjectDialogState();

export function openAddProject(option: AddProjectOption = "folder", target: string = THIS_COMPUTER): void {
  addProjectDialog.option = option;
  addProjectDialog.target = target;
  addProjectDialog.open = true;
}
