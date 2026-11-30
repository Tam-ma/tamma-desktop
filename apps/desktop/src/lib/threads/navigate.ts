/**
 * Navigate from a thread chip/link (agent message sender or target) to that
 * thread in the Desktop shell, clearing any unread agent-message indicator.
 */
import { daemon } from "../stores/daemon.svelte";
import { ui } from "../stores/ui.svelte";

export function openThread(threadId: string): void {
  if (!threadId) return;
  daemon.markAgentMessagesRead(threadId);

  if (daemon.state.projects.some((p) => p.id === threadId)) {
    daemon.selectProject(threadId);
    ui.closeView();
    return;
  }

  const sub = daemon.state.subThreads.find((s) => s.id === threadId);
  if (sub) {
    daemon.selectProject(sub.projectId);
    ui.dockTab = sub.id;
    ui.setDockPanel("threads");
    ui.closeView();
    return;
  }

  ui.treeSelection = threadId;
  ui.setDockPanel("tree");
  ui.closeView();
}
