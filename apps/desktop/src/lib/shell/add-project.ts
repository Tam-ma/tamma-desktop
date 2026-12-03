import { i18n } from "../i18n/i18n.svelte";
import type { MessageKey } from "../i18n/catalog.en";
import type { DaemonOp } from "../ipc/daemon-ops";
import { daemon } from "../stores/daemon.svelte";
import { ensureProject } from "../stores/projection";
import { ui } from "../stores/ui.svelte";

export type AddProjectNotice = { level: "info" | "error"; message: string };

/** The shell's own refusals of a typed folder path, shown in the UI's language. */
const TYPED_PATH_ERRORS: Record<string, MessageKey> = {
  "PROJECT.PATH_EMPTY": "project.path.empty",
  "PROJECT.PATH_RELATIVE": "project.path.relative",
  "PROJECT.PATH_INVALID": "project.path.invalid",
};

async function register(op: Extract<DaemonOp, { op: "project_add" }>): Promise<AddProjectNotice | undefined> {
  if (!daemon.isLive) return;
  try {
    const result = await daemon.call(op);
    if (!result || typeof result !== "object") return;
    if ("project_id" in result && typeof result.project_id === "string") {
      // The reply can arrive before the registration event.
      const project = ensureProject(daemon.state, result.project_id,
        "name" in result && typeof result.name === "string" ? result.name : result.project_id);
      project.registered = true;
      if ("path" in result && typeof result.path === "string") project.repoPath = result.path;
      daemon.selectProject(project.id);
    }
    if ("git_identity_warning" in result && typeof result.git_identity_warning === "string") {
      return { level: "info", message: result.git_identity_warning };
    }
  } catch (error) {
    const code = error && typeof error === "object" && "code" in error ? String(error.code) : "";
    const key = TYPED_PATH_ERRORS[code];
    if (key) return { level: "error", message: i18n.t(key) };
    return { level: "error", message: error instanceof Error ? error.message : String(error) };
  }
}

/** Adds a project from the folder dialog, or from a dropped folder's token. */
export function addProject(dropToken?: string) {
  return register(dropToken ? { op: "project_add", drop_token: dropToken } : { op: "project_add" });
}

/**
 * Adds a project from a typed or pasted folder path. The shell trims it, expands `~` and
 * refuses a relative path; the daemon then checks it exactly as a folder picked in the dialog.
 * The path is never logged or put in an event.
 */
export function addProjectFromPath(path: string) {
  return register({ op: "project_add", path });
}

export async function addProjectFromWindow(dropToken?: string) {
  const notice = await addProject(dropToken);
  if (notice) ui.notice = notice;
}
