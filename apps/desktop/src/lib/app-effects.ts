/**
 * Routes store effects (auto-open attention, native menu actions, validated
 * deep links, notices) to the UI store. Kept separate from components so the
 * wiring is unit-testable and registered exactly once.
 */
import { addProjectFromWindow } from "./shell/add-project-target.svelte";
import { cloneProgress, openAddProject } from "./shell/new-project.svelte";
import { usage } from "./stores/usage.svelte";
import { updates } from "./stores/updates.svelte";
import type { DaemonStore } from "./stores/daemon.svelte";
import { openThread } from "./threads/navigate";
import { newWorkflow } from "./shell/quit";
import type { Effect } from "./stores/reducer";
import type { UiStore } from "./stores/ui.svelte";
import { applyWorkflowRoute, openInTerminal } from "./shell/actions";
import { announcer } from "./a11y/announcer.svelte";
import { i18n } from "./i18n/i18n.svelte";
import { affectedWorkflows } from "./policy/dial";
import { rolesPrompt } from "./stores/rolesPrompt.svelte";
import { requirements } from "./requirements/requirements.svelte";
import { devruns } from "./devruns/devruns.svelte";
import { tammaAi } from "./brain/brain.svelte";

export function handleEffect(effect: Effect, daemon: DaemonStore, ui: UiStore): void {
  switch (effect.type) {
    case "limits.check":
      void usage.checkAccount(effect.id);
      return;
    case "limits.read":
      void usage.refresh({force: true});
      return;
    case "roles.appended":
      // The Roles page reloads (it keeps unsaved edits), and the change is said once.
      ui.rolesRevision += 1;
      void rolesPrompt.announceSetup();
      return;
    case "attention":
      ui.attention(effect.tab);
      return;
    case "notice":
      ui.notice = { level: effect.level, message: effect.message };
      if (effect.level === "error") announcer.announce("error", { message: effect.message });
      return;
    case "install_hosts.optional_blocked": {
      const count = effect.count;
      const key =
        count <= 1
          ? "installHosts.optionalBlockedOne"
          : count === 2
            ? "installHosts.optionalBlockedTwo"
            : count <= 10
              ? "installHosts.optionalBlockedFew"
              : "installHosts.optionalBlockedMany";
      ui.notice = {
        level: "info",
        message: i18n.t(key, { count }),
        action: {
          label: i18n.t("installHosts.openSettings"),
          run: () => ui.showSettings("automation", "net-hosts"),
        },
      };
      return;
    }
    case "announce":
      announcer.announce(effect.family, effect.params);
      return;
    case "lawh.refresh":
    case "tasks.refresh":
    case "peer.hydrate":
      return;
    case "requirements.refresh":
      void requirements.refresh();
      return;
    case "devruns.refresh":
      void devruns.refresh();
      return;
    case "chatQueue.refresh":
      void daemon.loadQueue(effect.projectId).catch(() => {});
      return;
    case "brain.waits.refresh":
      void tammaAi.loadWaits();
      return;
    case "policy": {
      if (effect.change.old !== null && effect.change.old === effect.change.new) return;
      const running = affectedWorkflows(daemon.state.projects);
      announcer.announce("policy", { old: effect.change.old ?? "—", new: effect.change.new, surface: effect.change.surface });
      // Mid-run toast only when a workflow is running: it re-reads policy at its next gate.
      ui.policyToast = running.length ? { change: effect.change, workflows: running } : null;
      return;
    }
    case "device_pairing_requested":
      return;
    case "quit_prompt":
      ui.quitCount = effect.count;
      return;
    case "thread":
      openThread(effect.id);
      return;
    case "project-drop":
      void (async () => { for (const token of effect.tokens) await addProjectFromWindow(token); })();
      return;
    case "clone-progress":
      cloneProgress.update(effect.requestId, effect.phase, effect.percent);
      return;
    case "menu":
      switch (effect.action) {
        case "add_project":
          // The Add project options, on Local folder (a dropped folder still adds directly).
          openAddProject("folder");
          return;
        case "check_updates":
          ui.showSettings("updates");
          void updates.check();
          return;
        case "command_palette":
          ui.openPalette();
          return;
        case "settings":
          ui.showSettings(ui.settingsSection, ui.settingsPage);
          return;
        case "inbox":
          ui.view = "inbox";
          return;
        case "new_workflow":
          newWorkflow();
          return;
        case "open_in_terminal": {
          const id = daemon.state.activeProjectId;
          if (id) void openInTerminal(id, ui.handoff?.workflowId === id ? (ui.handoff.cursor ?? undefined) : undefined, ui);
          else ui.notice = { level: "info", message: "Select a workflow to open it in a terminal." };
          return;
        }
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
        case "workflow":
          applyWorkflowRoute(r, daemon, ui);
          return;
        case "inbox":
          ui.view = "inbox";
          if (r.decisionId) ui.focusDecision = r.decisionId;
          return;
        case "decision":
          ui.openDecision(r.decisionId);
          return;
        case "settings":
          ui.showSettings(ui.settingsSection, ui.settingsPage);
          return;
        case "pair":
          ui.openPairing(r.sessionId);
          return;
      }
    }
  }
}

export function wireEffects(daemon: DaemonStore, ui: UiStore): () => void {
  return daemon.onEffect((e) => handleEffect(e, daemon, ui));
}
