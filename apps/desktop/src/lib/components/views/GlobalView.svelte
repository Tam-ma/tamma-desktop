<!--
  Global views (Config Studio · Usage & Limits · Tasks · Reading Room)
  render inside the center zone, so the left nav, right pane and sub-thread
  dock — the locked 4-zone shell — stay exactly where they are. Esc returns
  to the orc thread.
-->
<script lang="ts">
  import { ui, type GlobalView } from "../../stores/ui.svelte";
  import Icon, { type IconName } from "../primitives/Icon.svelte";
  import UsageLimits from "./UsageLimits.svelte";
  import ReadingRoom from "./ReadingRoom.svelte";
  import TasksBoard from "./TasksBoard.svelte";
  import KeybindingsEditor from "./KeybindingsEditor.svelte";
  import WelcomeView from "../welcome/WelcomeView.svelte";
  import LineageView from "../lineage/LineageView.svelte";
  import SettingsView from "../settings/SettingsView.svelte";
  import ActivityView from "../../activity/ActivityView.svelte";
  import AutomationTutorial from "../tutorial/AutomationTutorial.svelte";
  import { i18n } from "../../i18n/i18n.svelte";

  const META: Record<Exclude<GlobalView, "orc">, { title: string; subtitle: string; icon: IconName }> = $derived({
    config: { title: "Settings", subtitle: "Providers, appearance, projects, shortcuts and connections.", icon: "settings" },
    providers: { title: "Usage & Limits", subtitle: "What you have used, what is left on each account and what Tamma switches to next.", icon: "usage" },
    tasks: { title: "Tasks", subtitle: "Issues and milestones from your trackers. Point Tamma at any of them in one click.", icon: "kanban" },
    inbox: { title: "Reading Room", subtitle: "Every decision waiting for you, across projects.", icon: "book" },
    keybindings: { title: "Keybindings", subtitle: "Rebind any shortcut; conflicts are refused and every change can be reset.", icon: "command" },
    welcome: { title: i18n.t("view.welcome.title"), subtitle: i18n.t("view.welcome.subtitle"), icon: "sparkles" },
    connectors: { title: i18n.t("view.connectors.title"), subtitle: i18n.t("view.connectors.subtitle"), icon: "branch" },
    lineage: { title: i18n.t("view.lineage.title"), subtitle: i18n.t("view.lineage.subtitle"), icon: "layers" },
    preferences: { title: "Settings", subtitle: "Providers, appearance, projects, shortcuts and connections.", icon: "settings" },
    activity: { title: i18n.t("view.activity.title"), subtitle: i18n.t("view.activity.subtitle"), icon: "activity" },
    tutorial: { title: i18n.t("view.tutorial.title"), subtitle: i18n.t("view.tutorial.subtitle"), icon: "shield" },
  });
  const view = $derived(ui.view === "orc" ? null : ui.view);
  const meta = $derived(view ? META[view] : null);

  function onKeydown(e: KeyboardEvent): void {
    if (e.key !== "Escape" || e.defaultPrevented) return;
    // Escape while recording a shortcut cancels the recording, not the view.
    if (document.querySelector("[data-testid=keybindings-editor] .animate-pulse")) return;
    const t = e.target instanceof Element ? e.target : null;
    if (t?.closest("[role=dialog], [data-popover-content]")) return;
    // Only when focus is in the view (or nowhere) — Esc in the dock or right pane stays theirs.
    if (t && t !== document.body && t !== document.documentElement && !t.closest("[data-testid=global-view]")) return;
    e.preventDefault();
    ui.closeView();
  }
</script>

<svelte:window onkeydown={onKeydown} />

{#if view && meta}
  <section class="flex h-full min-h-0 flex-col bg-bg" aria-label={meta.title} data-testid="global-view" data-view={view}>
    <div class="flex shrink-0 items-center gap-3 border-b border-line px-6 py-3">
            <div class="min-w-0 flex-1">
        <h1 class="text-lg leading-tight font-semibold">{meta.title}</h1>
        <p class="mt-0.5 truncate text-xs text-muted">{meta.subtitle}</p>
      </div>
      <button type="button" class="btn btn-sm btn-ghost" onclick={() => ui.closeView()} aria-label="Back to chat (Esc)" data-testid="back-to-chat">
        <Icon name="arrowLeft" size={14} class="rtl:-scale-x-100" />Back to chat <span class="kbd">Esc</span>
      </button>
    </div>
    <div class="min-h-0 flex-1 {view === 'config' || view === 'preferences' ? 'overflow-hidden' : 'overflow-y-auto'}">
      {#if view === "config" || view === "preferences"}
        <SettingsView />
      {:else if view === "providers"}
        <UsageLimits />
      {:else if view === "tasks"}
        <TasksBoard />
      {:else if view === "keybindings"}
        <KeybindingsEditor />
      {:else if view === "welcome"}
        <WelcomeView />
      {:else if view === "tutorial"}
        <AutomationTutorial />
      {:else if view === "connectors"}
        <div class="mx-auto flex max-w-md flex-col items-center gap-3 p-8 text-center text-xs text-muted">
          <p>{i18n.t("connectors.emptyBody")}</p>
          <button type="button" class="btn btn-sm btn-primary" onclick={() => ui.showSettings("connectors")} data-testid="open-connectors-settings">
            Open Connectors in Settings
          </button>
        </div>
      {:else if view === "lineage"}
        <LineageView />
      {:else if view === "activity"}
        <ActivityView />
      {:else}
        <ReadingRoom />
      {/if}
    </div>
  </section>
{/if}
