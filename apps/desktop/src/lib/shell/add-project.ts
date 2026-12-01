import { daemon } from "../stores/daemon.svelte";
import { ensureProject } from "../stores/projection";
import { ui } from "../stores/ui.svelte";

export async function addProject(dropToken?: string) {
  if (!daemon.isLive) return;
  try {
    const result = await daemon.call(dropToken ? { op: "project_add", drop_token: dropToken } : { op: "project_add" });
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
      return { level: "info", message: result.git_identity_warning } as const;
    }
  } catch (error) {
    return { level: "error", message: error instanceof Error ? error.message : String(error) } as const;
  }
}

export async function addProjectFromWindow(dropToken?: string) {
  const notice = await addProject(dropToken);
  if (notice) ui.notice = notice;
}
