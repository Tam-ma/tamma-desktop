<script lang="ts">
  import { updates } from "../../stores/updates.svelte";
  import { Command, Dialog } from "bits-ui";
  import { isMacPlatform, type ShortcutAction } from "../../keybindings";
  import { openInTerminal } from "../../shell/actions";
  import { fuzzyScore } from "../../shell/fuzzy";
  import { isHandoffId } from "../../shell/handoff";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui, type ThemePref } from "../../stores/ui.svelte";
  import { VERBOSITIES, announcer } from "../../a11y/announcer.svelte";
  import { i18n, LOCALES } from "../../i18n/i18n.svelte";
  import { reversible } from "../../reversible/actions.svelte";

  import { requestQuit, newWorkflow } from "../../shell/quit";

  const isMac = typeof navigator !== "undefined" && isMacPlatform(navigator.userAgent);
  const key = (a: ShortcutAction): string => ui.shortcutLabel(a, isMac);
  const THEME_LABELS: Record<ThemePref, string> = { system: "Match system", dark: "Dark Quiet Studio", light: "Light Quiet Studio", "high-contrast": "High contrast" };

  interface PaletteItem {
    id: string;
    group: string;
    label: string;
    hint?: string | undefined;
    run: () => void;
  }

  const items = $derived.by((): PaletteItem[] => {
    const out: PaletteItem[] = [
      { id: "check-updates", group: "Settings", label: i18n.t("updates.check"), run: () => { ui.openSettings("general"); void updates.check(); } },
      { id: "left", group: "Layout", label: "Toggle left navigation", hint: key("toggleLeft"), run: () => ui.toggleLeft() },
      { id: "dock", group: "Layout", label: "Toggle sub-thread dock", hint: key("toggleDock"), run: () => ui.toggleDock() },
      { id: "right", group: "Layout", label: "Toggle right pane", hint: key("toggleRight"), run: () => ui.toggleRight() },
      { id: "zen", group: "Layout", label: "Zen focus", hint: key("toggleZen"), run: () => ui.toggleZen() },
      { id: "lawh", group: "Panes", label: "Open Lawh decisions", run: () => ui.openRight("lawh") },
      { id: "browser", group: "Panes", label: "Open browser preview", run: () => ui.openRight("browser") },
      { id: "sim", group: "Panes", label: "Open simulator", run: () => ui.openRight("simulator") },
      { id: "diff", group: "Panes", label: "Open diff / PR", run: () => ui.openRight("diff") },
      { id: "settings-providers", group: "Settings", label: "Providers · Add or configure AI accounts", run: () => ui.openSettings("providers") },
      { id: "settings-devices", group: "Settings", label: i18n.t("devices.palette"), run: () => ui.openSettings("devices") },
      { id: "config", group: "Settings", label: "Settings · Models & Routing (Config Studio)", run: () => ui.openSettings("routing") },
      { id: "providers", group: "Views", label: "Usage & Limits", hint: key("openUsage"), run: () => ui.openUsage("usage") },
      { id: "usage-card", group: "Views", label: "/usage-limits snapshot card", run: () => (ui.usageCard = true) },
      { id: "keybindings", group: "Settings", label: "Settings · Keybindings…", run: () => ui.openSettings("keybindings") },
      { id: "settings-tamma-ai", group: "Settings", label: "Settings · Tamma AI (Optional Cloud)", run: () => ui.openSettings("tamma-ai") },
      { id: "limits", group: "Views", label: "Usage & Limits · Limits tab", run: () => ui.openUsage("limits") },
      { id: "dock-terminal", group: "Panes", label: "Open terminal in the dock", run: () => { ui.setDockPanel("terminal"); if (!ui.showDock) ui.toggleDock(); } },
      { id: "dock-tree", group: "Panes", label: "Open thread tree in the dock", run: () => { ui.setDockPanel("tree"); if (!ui.showDock) ui.toggleDock(); } },
      { id: "theme", group: "Theme", label: "Toggle light / dark theme", run: () => ui.toggleTheme() },
      ...(["dark", "light", "high-contrast", "system"] as const).map((t) => ({ id: `theme-${t}`, group: "Theme", label: `Theme: ${THEME_LABELS[t]}`, hint: ui.theme === t ? "current" : undefined, run: () => ui.setTheme(t) })),
      { id: "tasks", group: "Views", label: "Tasks board", run: () => ui.openView("tasks") },
      { id: "inbox", group: "Views", label: "Reading Room inbox", run: () => ui.openView("inbox") },
      { id: "orc", group: "Views", label: "Back to main thread", run: () => ui.closeView() },
      { id: "welcome", group: "Views", label: i18n.t("palette.welcome"), run: () => ui.openView("welcome") },
      { id: "connectors", group: "Views", label: i18n.t("palette.connectors"), run: () => ui.openView("connectors") },
      { id: "lineage", group: "Views", label: i18n.t("palette.lineage"), run: () => ui.openView("lineage") },
      { id: "preferences", group: "Settings", label: i18n.t("palette.preferences"), run: () => ui.openView("preferences") },
      { id: "dial", group: "Settings", label: i18n.t("palette.dial"), hint: key("openDial"), run: () => (ui.dialOpen = true) },
      { id: "history", group: "Settings", label: i18n.t("palette.history"), run: () => (reversible.historyOpen = true) },
      ...LOCALES.map((l) => ({ id: `lang-${l}`, group: "Settings", label: i18n.t("palette.language", { lang: i18n.t(`prefs.lang.${l}`) }), hint: i18n.locale === l ? "current" : undefined, run: () => i18n.setLocale(l) })),
      ...VERBOSITIES.map((v) => ({ id: `verbosity-${v}`, group: "Settings", label: i18n.t("palette.verbosity", { level: i18n.t(`prefs.verbosity.${v}`) }), hint: announcer.verbosity === v ? "current" : undefined, run: () => announcer.setVerbosity(v) })),
      { id: "open", group: "App", label: i18n.t("app.open"), run: () => ui.closeView() },
      { id: "new", group: "App", label: i18n.t("app.new"), run: newWorkflow },
      { id: "quit", group: "App", label: i18n.t("app.quit"), run: () => void requestQuit() },
    ];
    for (const item of daemon.activeThread) {
      if (item.kind === "divider") {
        out.push({ id: `task-${item.id}`, group: "Jump to task", label: item.label, run: () => (ui.jumpTarget = item.id) });
      }
    }
    const active = daemon.state.activeProjectId;
    if (active && isHandoffId(active)) {
      const cursor = ui.handoff?.workflowId === active ? (ui.handoff.cursor ?? undefined) : undefined;
      out.push({ id: "open-in-terminal", group: "Handoff", label: "Open in terminal (tamma attach)", run: () => void openInTerminal(active, cursor) });
    }
    for (const p of daemon.state.projects) {
      out.push({ id: `proj-${p.id}`, group: "Switch project", label: p.name, hint: p.id === active ? "current" : undefined, run: () => daemon.selectProject(p.id) });
    }
    return out;
  });

  const groups = $derived([...new Set(items.map((i) => i.group))]);

  function run(item: PaletteItem): void {
    ui.paletteOpen = false;
    item.run();
  }
</script>

<Dialog.Root bind:open={ui.paletteOpen} onOpenChange={(open) => { if (open) ui.rememberFocus(); }}>
  <Dialog.Portal>
    <Dialog.Overlay class="fixed inset-0 z-40 bg-black/40" />
    <Dialog.Content
      onCloseAutoFocus={(e) => {
        // Escape / selection returns focus to exactly where it was before ⌘K.
        if (ui.restoreFocus()) e.preventDefault();
      }}
      class="fixed top-[15%] left-1/2 z-50 w-[560px] max-w-[90vw] -translate-x-1/2 overflow-hidden rounded-lg border border-border bg-surface shadow-2xl">
      <Dialog.Title class="sr-only">Command palette</Dialog.Title>
      <Command.Root class="flex flex-col" label="Command palette" filter={(value, search) => fuzzyScore(search, value)}>
        <Command.Input class="h-11 border-b border-border bg-transparent px-4 text-sm outline-none placeholder:text-muted" placeholder="Type a command, workflow, view or theme…" />
        <Command.List class="max-h-80 overflow-y-auto p-1">
          <Command.Viewport>
            <Command.Empty class="px-3 py-6 text-center text-xs text-muted">No matches.</Command.Empty>
            {#each groups as group (group)}
              <Command.Group>
                <Command.GroupHeading class="px-3 pt-2 pb-1 text-[10px] font-semibold tracking-wider text-muted uppercase">{group}</Command.GroupHeading>
                <Command.GroupItems>
                  {#each items.filter((i) => i.group === group) as item (item.id)}
                    <Command.Item value={`${group} ${item.label}`} onSelect={() => run(item)} class="flex cursor-default items-center rounded px-3 py-1.5 text-sm data-selected:bg-raised">
                      <span>{item.label}</span>
                      {#if item.hint}<span class="ml-auto font-mono text-[11px] text-muted">{item.hint}</span>{/if}
                    </Command.Item>
                  {/each}
                </Command.GroupItems>
              </Command.Group>
            {/each}
          </Command.Viewport>
        </Command.List>
      </Command.Root>
    </Dialog.Content>
  </Dialog.Portal>
</Dialog.Root>
