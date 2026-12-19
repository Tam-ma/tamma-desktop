/**
 * UI actions shared by the TopBar, the command palette and the native menu so
 * every entry point behaves identically.
 */
import type { DaemonStore } from "../stores/daemon.svelte";
import type { UiStore } from "../stores/ui.svelte";
import { ui as uiStore } from "../stores/ui.svelte";
import { i18n } from "../i18n/i18n.svelte";
import type { DeepLinkRoute } from "../ipc/types";
import { attachCommand, copyText, isHandoffId, placementFor, type HandoffTab } from "./handoff";

/**
 * "Open in terminal": copies the direct `tamma attach` argv for the workflow so
 * the terminal attaches to the same live stream (and, after a handoff, resumes
 * after the same cursor). Never spawns a shell with interpolated input.
 */
export async function openInTerminal(workflowId: string, cursor?: number, ui: UiStore = uiStore): Promise<string | null> {
  if (!isHandoffId(workflowId)) {
    ui.notice = { level: "error", message: "This workflow id cannot be handed to a terminal." };
    return null;
  }
  const cmd = attachCommand(workflowId, cursor);
  const copied = await copyText(cmd);
  ui.notice = {
    level: "info",
    message: copied ? `Copied "${cmd}" — paste it in a terminal to attach to this workflow.` : `Run "${cmd}" in a terminal to attach to this workflow.`,
  };
  return cmd;
}

/**
 * Applies an inbound `tamma://workflow/...` route (CLI `/desktop`, `tamma
 * handoff desktop`, or any validated deep link). Focus-only: no workflow is
 * created, no turn is repeated, unread watermarks are untouched.
 */
export function applyWorkflowRoute(route: Extract<DeepLinkRoute, { route: "workflow" }>, daemon: DaemonStore, ui: UiStore, now: number = Date.now()): boolean {
  const project = daemon.state.projects.find((p) => p.id === route.workflowId);
  if (!project) {
    ui.notice = { level: "error", message: `Unknown workflow ${route.workflowId}` };
    return false;
  }
  daemon.selectProject(project.id);
  ui.closeView();
  const tab: HandoffTab = route.tab ?? (route.view === "pr" ? "pr" : "thread");
  const place = placementFor(tab);
  if (place.right === "diff" && !ui.showDiffPrTab) {
    ui.openRight("overview");
    ui.notice = {
      level: "info",
      message: i18n.t("overview.diffHiddenNotice"),
      action: {
        label: i18n.t("overview.diffHiddenAction"),
        run: () => ui.showSettings("appearance", "window"),
      },
    };
  } else if (place.right) {
    ui.openRight(place.right);
  }
  if (place.dock) ui.setDockPanel(place.dock);
  ui.handoff = { workflowId: project.id, cursor: route.cursor ?? null, tab, at: now };
  if (route.cursor !== undefined && !(place.right === "diff" && !ui.showDiffPrTab)) {
    ui.notice = { level: "info", message: `Continuing ${project.name} from the terminal (after event ${route.cursor}).` };
  }
  return true;
}
