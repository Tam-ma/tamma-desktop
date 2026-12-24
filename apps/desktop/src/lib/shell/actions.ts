/**
 * UI actions shared by the TopBar, the command palette and the native menu so
 * every entry point behaves identically.
 */
import type { DaemonStore } from "../stores/daemon.svelte";
import type { UiStore } from "../stores/ui.svelte";
import { ui as uiStore } from "../stores/ui.svelte";
import type { DeepLinkRoute } from "../ipc/types";
import { attachCommand, copyText, isHandoffId, placementFor, type HandoffTab } from "./handoff";
import { i18n } from "../i18n/i18n.svelte";

/**
 * "Open in terminal": copies the direct `tamma attach` argv for the workflow so
 * the terminal attaches to the same live stream (and, after a handoff, resumes
 * after the same cursor). Never spawns a shell with interpolated input.
 */
export async function openInTerminal(workflowId: string, cursor?: number, ui: UiStore = uiStore): Promise<string | null> {
  if (!isHandoffId(workflowId)) {
    ui.notice = { level: "error", message: i18n.t("handoff.badId") };
    return null;
  }
  const cmd = attachCommand(workflowId, cursor);
  const copied = await copyText(cmd);
  ui.notice = {
    level: "info",
    message: copied ? i18n.t("handoff.copied", { command: i18n.ltr(cmd) }) : i18n.t("handoff.run", { command: i18n.ltr(cmd) }),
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
    ui.notice = { level: "error", message: i18n.t("handoff.unknown", { id: i18n.ltr(route.workflowId) }) };
    return false;
  }
  daemon.selectProject(project.id);
  ui.closeView();
  const tab: HandoffTab = route.tab ?? (route.view === "pr" ? "pr" : "thread");
  const place = placementFor(tab);
  if (place.right) ui.openRight(place.right);
  if (place.dock) ui.setDockPanel(place.dock);
  ui.handoff = { workflowId: project.id, cursor: route.cursor ?? null, tab, at: now };
  if (route.cursor !== undefined) {
    ui.notice = { level: "info", message: i18n.t("handoff.continuing", { project: project.name }) };
  }
  return true;
}
