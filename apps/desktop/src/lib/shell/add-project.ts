import { i18n } from "../i18n/i18n.svelte";
import type { MessageKey } from "../i18n/catalog.en";
import type { DaemonOp } from "../ipc/daemon-ops";
import { openExternal } from "../shell/open-external";
import { daemon } from "../stores/daemon.svelte";
import { ensureProject } from "../stores/projection";
import {
  missingToolFromError,
  resolveToolOs,
  systemToolInstallFor,
  type SystemToolId,
} from "../tools/install-links";

export type AddProjectNotice = {
  level: "info" | "error";
  message: string;
  missingTool?: SystemToolId;
  action?: { label: string; run: () => void };
};

/** Builds an install-docs notice action for a missing tool, opened only when the person clicks it. */
export function missingToolNoticeAction(tool: SystemToolId): { label: string; run: () => void } | undefined {
  const info = systemToolInstallFor(tool, resolveToolOs(daemon.connection.platform));
  if (!info) return undefined;
  return {
    label: i18n.t("tool.install.docs", { tool: info.spec.label }),
    run: () => {
      void openExternal(info.entry.docsUrl).catch(() => {});
    },
  };
}

/** Refusals of a folder (the shell's checks of a typed path, then Tamma's), in the UI's language. */
const TYPED_PATH_ERRORS: Record<string, MessageKey> = {
  "PROJECT.PATH_EMPTY": "project.path.empty",
  "PROJECT.PATH_RELATIVE": "project.path.relative",
  "PROJECT.PATH_INVALID": "project.path.invalid",
  // A folder without Git is added (no Git features); these folders are refused.
  "PROJECT.NOT_REPO_ROOT": "project.add.notRepoRoot",
  "PROJECT.FOLDER_REFUSED": "project.add.folderRefused",
  "PROJECT.GIT_UNREADABLE": "project.add.gitUnreadable",
  "GIT.NOT_FOUND": "project.git.error.notFound",
};

/** What registering a folder did: `added` once Tamma knows the project; `notice` to show. */
export interface AddProjectResult {
  added: boolean;
  /** The project's id, once added. */
  projectId?: string;
  notice?: AddProjectNotice;
}

async function register(op: Extract<DaemonOp, { op: "project_add" }>): Promise<AddProjectResult> {
  if (!daemon.isLive) return { added: false, notice: { level: "error", message: i18n.t("project.add.notConnected") } };
  try {
    const result = await daemon.call(op);
    // Null: the person closed the folder dialog.
    if (!result || typeof result !== "object") return { added: false };
    let added = false;
    let projectId: string | undefined;
    if ("project_id" in result && typeof result.project_id === "string") {
      // The reply can arrive before the registration event.
      const project = ensureProject(daemon.state, result.project_id,
        "name" in result && typeof result.name === "string" ? result.name : result.project_id);
      project.registered = true;
      if ("path" in result && typeof result.path === "string") project.repoPath = result.path;
      if ("git" in result && typeof result.git === "boolean") project.git = result.git;
      daemon.selectProject(project.id);
      added = true;
      projectId = project.id;
    }
    const id = projectId === undefined ? {} : { projectId };
    if ("git_identity_warning" in result && typeof result.git_identity_warning === "string") {
      return { added, ...id, notice: { level: "info", message: result.git_identity_warning } };
    }
    return { added, ...id };
  } catch (error) {
    const code = error && typeof error === "object" && "code" in error ? String(error.code) : "";
    const key = TYPED_PATH_ERRORS[code];
    const missingTool = missingToolFromError(error) ?? undefined;
    const action = missingTool ? missingToolNoticeAction(missingTool) : undefined;
    const extra = { ...(missingTool ? { missingTool } : {}), ...(action ? { action } : {}) };
    if (key) return { added: false, notice: { level: "error", message: i18n.t(key), ...extra } };
    return {
      added: false,
      notice: { level: "error", message: error instanceof Error ? error.message : String(error), ...extra },
    };
  }
}

/** Adds a project from the folder dialog, or from a dropped folder's token. */
export function addProjectResult(dropToken?: string): Promise<AddProjectResult> {
  return register(dropToken ? { op: "project_add", drop_token: dropToken } : { op: "project_add" });
}

/**
 * Adds a project from a typed or pasted folder path. The shell trims it, expands `~` and
 * refuses a relative path; the daemon then checks it exactly as a folder picked in the dialog.
 * The path is never logged or put in an event.
 */
export function addPathResult(path: string): Promise<AddProjectResult> {
  return register({ op: "project_add", path });
}

/** `addProjectResult`, for callers that only show its notice. */
export async function addProject(dropToken?: string): Promise<AddProjectNotice | undefined> {
  return (await addProjectResult(dropToken)).notice;
}

/** `addPathResult`, for callers that only show its notice. */
export async function addProjectFromPath(path: string): Promise<AddProjectNotice | undefined> {
  return (await addPathResult(path)).notice;
}
