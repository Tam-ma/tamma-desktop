/**
 * Routes store effects (auto-open attention, native menu actions, validated
 * deep links, notices) to the UI store. Kept separate from components so the
 * wiring is unit-testable and registered exactly once.
 */
import type { DaemonStore } from "./stores/daemon.svelte";
import type { Effect } from "./stores/reducer";
import type { UiStore } from "./stores/ui.svelte";

export function handleEffect(effect: Effect, daemon: DaemonStore, ui: UiStore): void {
  switch (effect.type) {
    case "attention":
      ui.attention(effect.tab);
      return;
    case "notice":
      ui.notice = { level: effect.level, message: effect.message };
      return;
    case "menu":
      switch (effect.action) {
        case "command_palette":
          ui.paletteOpen = true;
          return;
        case "settings":
          ui.view = "config";
          return;
        case "inbox":
          ui.view = "inbox";
          return;
        case "stop_daemon":
          ui.stopDaemonOpen = true;
          return;
        case "new_workflow":
          ui.notice = { level: "info", message: "Type your request in the orc composer to start a workflow." };
          return;
        case "open_in_terminal":
          ui.notice = { level: "info", message: "Open in Terminal arrives with the D1-5 CLI handoff." };
          return;
        case "open":
        case "quit_ui":
          return;
      }
      return;
    case "route": {
      const r = effect.route;
      switch (r.route) {
        case "new":
          // Never auto-executed: requires explicit confirmation, then only stages a draft.
          ui.pendingNewWorkflow = { prompt: r.prefill.prompt ?? "", source: r.prefill.source ?? null };
          return;
        case "workflow": {
          const project = daemon.state.projects.find((p) => p.id === r.workflowId);
          if (project) daemon.selectProject(project.id);
          else ui.notice = { level: "error", message: `Unknown workflow ${r.workflowId}` };
          if (r.view === "pr") ui.openRight("diff");
          return;
        }
        case "inbox":
          ui.view = "inbox";
          if (r.decisionId) ui.focusDecision = r.decisionId;
          return;
        case "decision":
          ui.focusDecision = r.decisionId;
          ui.openRight("lawh");
          return;
        case "settings":
          ui.view = "config";
          return;
        case "pair":
          ui.notice = { level: "info", message: "Mobile pairing arrives with epic D7." };
          return;
      }
    }
  }
}

export function wireEffects(daemon: DaemonStore, ui: UiStore): () => void {
  return daemon.onEffect((e) => handleEffect(e, daemon, ui));
}
