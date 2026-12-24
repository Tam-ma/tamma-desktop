<script lang="ts">
  import { updates } from "../../stores/updates.svelte";
  import { Command, Dialog } from "bits-ui";
  import { isMacPlatform, type ShortcutAction } from "../../keybindings";
  import { openInTerminal } from "../../shell/actions";
  import { fuzzyScore } from "../../shell/fuzzy";
  import { isHandoffId } from "../../shell/handoff";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui, type ThemePref } from "../../stores/ui.svelte";
  import { SETTINGS_SECTIONS } from "../../settings/pages";
  import { VERBOSITIES, announcer } from "../../a11y/announcer.svelte";
  import { i18n, LOCALES } from "../../i18n/i18n.svelte";
  import { reversible } from "../../reversible/actions.svelte";

  import { requestQuit, newWorkflow } from "../../shell/quit";

  const isMac = typeof navigator !== "undefined" && isMacPlatform(navigator.userAgent);
  const key = (a: ShortcutAction): string => ui.shortcutLabel(a, isMac);
  const GROUPS = ["settings", "layout", "panes", "views", "theme", "app", "task", "handoff", "project"] as const;
  type PaletteGroup = (typeof GROUPS)[number];
  const settingsLabel = (...parts: string[]): string => [i18n.t("view.settings.title"), ...parts].join(" · ");
  const current = (on: boolean): string | undefined => (on ? i18n.t("palette.current") : undefined);

  interface PaletteItem {
    id: string;
    group: PaletteGroup;
    label: string;
    hint?: string | undefined;
    /** Extra words the fuzzy search may match (not shown). */
    keywords?: string | undefined;
    run: () => void;
  }

  const items = $derived.by((): PaletteItem[] => {
    const out: PaletteItem[] = [
      { id: "check-updates", group: "settings", label: i18n.t("updates.check"), run: () => { ui.showSettings("updates"); void updates.check(); } },
      // Every Settings page is reachable by name; the list comes from the same map as the Settings sidebar.
      ...SETTINGS_SECTIONS.flatMap((s) => s.pages.map((p): PaletteItem => ({
        id: `settings-${s.id}-${p.id}`,
        group: "settings",
        label: s.pages.length > 1 ? settingsLabel(s.label, p.label) : settingsLabel(s.label),
        keywords: p.keywords,
        run: () => ui.showSettings(s.id, p.id),
      }))),
      { id: "pair-phone", group: "settings", label: i18n.t("devices.palette"), run: () => ui.showSettings("devices", "devices") },
      { id: "left", group: "layout", label: i18n.t("shortcut.toggleLeft"), hint: key("toggleLeft"), run: () => ui.toggleLeft() },
      { id: "dock", group: "layout", label: i18n.t("shortcut.toggleDock"), hint: key("toggleDock"), run: () => ui.toggleDock() },
      { id: "right", group: "layout", label: i18n.t("shortcut.toggleRight"), hint: key("toggleRight"), run: () => ui.toggleRight() },
      { id: "zen", group: "layout", label: i18n.t("shortcut.toggleZen"), hint: key("toggleZen"), run: () => ui.toggleZen() },
      { id: "lawh", group: "panes", label: i18n.t("palette.openDecisions"), run: () => ui.openRight("lawh") },
      { id: "browser", group: "panes", label: i18n.t("palette.openBrowser"), run: () => ui.openRight("browser") },
      { id: "sim", group: "panes", label: i18n.t("palette.openSimulator"), run: () => ui.openRight("simulator") },
      { id: "diff", group: "panes", label: i18n.t("palette.openDiff"), run: () => ui.openRight("diff") },
      { id: "providers", group: "views", label: i18n.t("usageLimits.title"), hint: key("openUsage"), run: () => ui.openUsage("usage") },
      { id: "usage-card", group: "views", label: i18n.t("palette.usageCard"), run: () => (ui.usageCard = true) },
      { id: "limits", group: "views", label: i18n.t("palette.limitsTab"), run: () => ui.openUsage("limits") },
      { id: "dock-terminal", group: "panes", label: i18n.t("palette.openTerminal"), run: () => { if (ui.settingsOpen) ui.closeView(); ui.setDockPanel("terminal"); if (!ui.showDock) ui.toggleDock(); } },
      { id: "dock-tree", group: "panes", label: i18n.t("palette.openTree"), run: () => { if (ui.settingsOpen) ui.closeView(); ui.setDockPanel("tree"); if (!ui.showDock) ui.toggleDock(); } },
      { id: "theme", group: "theme", label: i18n.t("palette.toggleTheme"), run: () => ui.toggleTheme() },
      ...(["dark", "light", "high-contrast", "system"] as const).map((t): PaletteItem => ({ id: `theme-${t}`, group: "theme", label: i18n.t("palette.theme", { theme: i18n.t(`prefs.theme.${t}`) }), hint: current(ui.theme === t), run: () => ui.setTheme(t) })),
      { id: "tasks", group: "views", label: i18n.t("palette.tasks"), run: () => ui.openView("tasks") },
      { id: "inbox", group: "views", label: i18n.t("nav.reading.title"), run: () => ui.openView("inbox") },
      { id: "orc", group: "views", label: i18n.t("view.back"), run: () => ui.closeView() },
      { id: "welcome", group: "views", label: i18n.t("palette.welcome"), run: () => ui.openView("welcome") },
      { id: "lineage", group: "views", label: i18n.t("palette.lineage"), run: () => ui.openView("lineage") },
      { id: "dial", group: "settings", label: i18n.t("palette.dial"), hint: key("openDial"), run: () => (ui.dialOpen = true) },
      { id: "history", group: "settings", label: i18n.t("palette.history"), run: () => (reversible.historyOpen = true) },
      ...LOCALES.map((l): PaletteItem => ({ id: `lang-${l}`, group: "settings", label: i18n.t("palette.language", { lang: i18n.t(`prefs.lang.${l}`) }), hint: current(i18n.locale === l), run: () => i18n.setLocale(l) })),
      ...VERBOSITIES.map((v): PaletteItem => ({ id: `verbosity-${v}`, group: "settings", label: i18n.t("palette.verbosity", { level: i18n.t(`prefs.verbosity.${v}`) }), hint: current(announcer.verbosity === v), run: () => announcer.setVerbosity(v) })),
      { id: "open", group: "app", label: i18n.t("app.open"), run: () => ui.closeView() },
      { id: "new", group: "app", label: i18n.t("app.new"), run: newWorkflow },
      { id: "quit", group: "app", label: i18n.t("app.quit"), run: () => void requestQuit() },
    ];
    for (const item of daemon.activeThread) {
      if (item.kind === "divider") {
        out.push({ id: `task-${item.id}`, group: "task", label: item.label, run: () => (ui.jumpTarget = item.id) });
      }
    }
    const active = daemon.state.activeProjectId;
    if (active && isHandoffId(active)) {
      const cursor = ui.handoff?.workflowId === active ? (ui.handoff.cursor ?? undefined) : undefined;
      out.push({ id: "open-in-terminal", group: "handoff", label: i18n.t("handoff.open"), run: () => void openInTerminal(active, cursor) });
    }
    for (const p of daemon.state.projects) {
      out.push({ id: `proj-${p.id}`, group: "project", label: p.name, hint: current(p.id === active), run: () => daemon.selectProject(p.id) });
    }
    return out;
  });

  const groups = $derived(GROUPS.filter((g) => items.some((i) => i.group === g)));

  /** A whole typed word that starts one of an item's keywords ranks it just below a label match. */
  function keywordScore(search: string, keywords: string[] | undefined): number {
    const words = search.trim().toLowerCase().split(/\s+/).filter((w) => w.length >= 3);
    if (!keywords?.length || words.length === 0) return 0;
    return words.every((w) => keywords.some((k) => k.startsWith(w))) ? 0.4 : 0;
  }

  function run(item: PaletteItem): void {
    ui.paletteOpen = false;
    item.run();
  }
</script>

<Dialog.Root bind:open={ui.paletteOpen} onOpenChange={(open) => { if (open) ui.rememberFocus(); }}>
  <Dialog.Portal>
    <Dialog.Overlay class="fixed inset-0 z-40 bg-scrim" />
    <Dialog.Content
      onCloseAutoFocus={(e) => {
        // Escape / selection returns focus to exactly where it was before ⌘K.
        if (ui.restoreFocus()) e.preventDefault();
      }}
      class="pop-surface fixed top-[14%] left-1/2 z-50 w-[560px] max-w-[90vw] -translate-x-1/2 overflow-hidden">
      <Dialog.Title class="sr-only">{i18n.t("palette.title")}</Dialog.Title>
      <Command.Root class="flex flex-col" label={i18n.t("palette.title")} filter={(value, search, keywords) => Math.max(fuzzyScore(search, value), keywordScore(search, keywords))}>
        <Command.Input class="h-11 border-b border-line bg-transparent px-4 text-sm outline-none placeholder:text-faint" placeholder={i18n.t("palette.placeholder")} />
        <Command.List class="max-h-[22rem] overflow-y-auto p-1.5">
          <Command.Viewport>
            <Command.Empty class="px-3 py-8 text-center text-[13px] text-muted">{i18n.t("palette.empty")}</Command.Empty>
            {#each groups as group (group)}
              <Command.Group>
                <Command.GroupHeading class="px-2.5 pt-2.5 pb-1 text-xs font-medium text-faint">{i18n.t(`palette.group.${group}`)}</Command.GroupHeading>
                <Command.GroupItems>
                  {#each items.filter((i) => i.group === group) as item (item.id)}
                    <Command.Item value={`${i18n.t(`palette.group.${group}`)} ${item.label}`} keywords={item.keywords?.split(" ") ?? []} onSelect={() => run(item)} class="flex h-8 cursor-default items-center rounded-control px-2.5 text-[13px] data-selected:bg-active">
                      <span dir="auto">{item.label}</span>
                      {#if item.hint}<bdi class="ms-auto ps-3 font-mono text-2xs text-faint">{item.hint}</bdi>{/if}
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
