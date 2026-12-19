<script lang="ts">
  import { plainText } from "../../text-entry";
  import { openAddProject, startWithoutProject } from "../../shell/new-project.svelte";
  import { updates } from "../../stores/updates.svelte";
  import { Command, Dialog } from "bits-ui";
  import { isMacPlatform, type ShortcutAction } from "../../keybindings";
  import { openInTerminal } from "../../shell/actions";
  import { fuzzyScore } from "../../shell/fuzzy";
  import { isHandoffId } from "../../shell/handoff";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui, type ThemePref } from "../../stores/ui.svelte";
  import { settingsSections } from "../../settings/pages";
  import { VERBOSITIES, announcer } from "../../a11y/announcer.svelte";
  import { i18n } from "../../i18n/i18n.svelte";
  import { tutorial } from "../../stores/tutorial.svelte";
  import { reversible } from "../../reversible/actions.svelte";

  import { requestQuit, newWorkflow } from "../../shell/quit";

  const isMac = typeof navigator !== "undefined" && isMacPlatform(navigator.userAgent);
  const key = (a: ShortcutAction): string => ui.shortcutLabel(a, isMac);
  const THEME_LABELS: Record<ThemePref, string> = { system: "Match system", dark: "Dark", light: "Light", "high-contrast": "High contrast" };

  interface PaletteItem {
    id: string;
    group: string;
    label: string;
    hint?: string | undefined;
    /** Extra words the fuzzy search may match (not shown). */
    keywords?: string | undefined;
    run: () => void;
  }

  interface ContextHit {
    project_id: string;
    thread_key: string;
    seq: number;
    provider_instance_id?: string | null;
    model?: string | null;
    snippet: string;
    context_ref: string;
  }

  let searchInput = $state("");
  let contextHits = $state<ContextHit[]>([]);
  let searchSeq = 0;

  $effect(() => {
    const q = searchInput.trim();
    const seq = ++searchSeq;
    if (!ui.paletteOpen || !daemon.isLive || q.length < 2) {
      contextHits = [];
      return;
    }
    const timer = setTimeout(() => {
      void daemon
        .call({
          op: "context_search",
          query: q,
          all_projects: true,
          limit: 8,
        })
        .then((res) => {
          if (seq !== searchSeq) return;
          const raw = (res as { hits?: unknown })?.hits;
          if (!Array.isArray(raw)) {
            contextHits = [];
            return;
          }
          contextHits = raw
            .filter(
              (h): h is ContextHit =>
                typeof h === "object" &&
                h !== null &&
                typeof (h as Record<string, unknown>)["context_ref"] === "string" &&
                typeof (h as Record<string, unknown>)["snippet"] === "string",
            )
            .slice(0, 8);
        })
        .catch(() => {
          if (seq === searchSeq) contextHits = [];
        });
    }, 150);
    return () => clearTimeout(timer);
  });

  const items = $derived.by((): PaletteItem[] => {
    const out: PaletteItem[] = [
      ...(daemon.isLive
        ? [
            { id: "add-project", group: "App", label: i18n.t("project.add"), keywords: "add project folder directory open clone repository repo git url github gitlab", run: () => openAddProject("folder") },
            { id: "new-project", group: "App", label: i18n.t("palette.newProject"), keywords: "new project create empty folder", run: () => openAddProject("new") },
            { id: "clone-project", group: "App", label: i18n.t("palette.cloneProject"), keywords: "clone git url remote repository repo github gitlab", run: () => openAddProject("url") },
          ]
        : []),
      ...(daemon.scratch ? [{ id: "no-project", group: "App", label: i18n.t("palette.noProject"), keywords: "scratch without no project thread chat", run: () => void startWithoutProject() }] : []),
      { id: "check-updates", group: "Settings", label: i18n.t("updates.check"), run: () => { ui.showSettings("updates"); void updates.check(); } },
      // Every Settings page is reachable by name; the list comes from the same map as the Settings sidebar.
      ...settingsSections(i18n.experimental).flatMap((s) => s.pages.map((p) => ({
        id: `settings-${s.id}-${p.id}`,
        group: "Settings",
        label: s.pages.length > 1 ? `Settings · ${s.label} · ${p.label}` : `Settings · ${s.label}`,
        keywords: p.keywords,
        run: () => ui.showSettings(s.id, p.id),
      }))),
      { id: "pair-phone", group: "Settings", label: i18n.t("devices.palette"), run: () => ui.showSettings("devices", "devices") },
      { id: "left", group: "Layout", label: "Show or hide the sidebar", hint: key("toggleLeft"), run: () => ui.toggleLeft() },
      { id: "dock", group: "Layout", label: "Show or hide the sub-agent panel", hint: key("toggleDock"), run: () => ui.toggleDock() },
      { id: "right", group: "Layout", label: "Show or hide the side panel", hint: key("toggleRight"), run: () => ui.toggleRight() },
      { id: "zen", group: "Layout", label: "Focus mode", hint: key("toggleZen"), run: () => ui.toggleZen() },
      { id: "overview", group: "Panes", label: "Open overview", run: () => ui.openRight("overview") },
      { id: "lawh", group: "Panes", label: "Open decisions", run: () => ui.openRight("lawh") },
      ...(i18n.browserEnabled
        ? [{ id: "browser", group: "Panes", label: "Open browser preview", run: () => ui.openRight("browser") }]
        : []),
      ...(i18n.simulatorEnabled
        ? [{ id: "sim", group: "Panes", label: "Open simulator", run: () => ui.openRight("simulator") }]
        : []),
      ...(ui.showDiffPrTab
        ? [{ id: "diff", group: "Panes", label: "Open diff / PR", run: () => ui.openRight("diff") }]
        : []),
      { id: "providers", group: "Views", label: "Usage & Limits", hint: key("openUsage"), run: () => ui.openUsage("usage") },
      { id: "usage-card", group: "Views", label: "Show usage limits in the chat", run: () => (ui.usageCard = true) },
      { id: "limits", group: "Views", label: "Usage & Limits · Limits tab", run: () => ui.openUsage("limits") },
      { id: "dock-terminal", group: "Panes", label: "Open the terminal panel", run: () => { if (ui.settingsOpen) ui.closeView(); ui.setDockPanel("terminal"); if (!ui.showDock) ui.toggleDock(); } },
      { id: "dock-tree", group: "Panes", label: "Open the thread tree", run: () => { if (ui.settingsOpen) ui.closeView(); ui.setDockPanel("tree"); if (!ui.showDock) ui.toggleDock(); } },
      { id: "theme", group: "Theme", label: "Toggle light / dark theme", run: () => ui.toggleTheme() },
      ...(["dark", "light", "high-contrast", "system"] as const).map((t) => ({ id: `theme-${t}`, group: "Theme", label: `Theme: ${THEME_LABELS[t]}`, hint: ui.theme === t ? "current" : undefined, run: () => ui.setTheme(t) })),
      { id: "tasks", group: "Views", label: "Tasks board", run: () => ui.openView("tasks") },
      { id: "inbox", group: "Views", label: "Decisions waiting for you", run: () => ui.openView("inbox") },
      ...(daemon.activeProject ? [{ id: "activity", group: "Views", label: i18n.t("view.activity.title"), run: () => ui.openView("activity") }] : []),
      { id: "orc", group: "Views", label: "Back to chat", run: () => ui.closeView() },
      { id: "welcome", group: "Views", label: i18n.t("palette.welcome"), run: () => ui.openView("welcome") },
      { id: "tutorial", group: "Views", label: i18n.t("palette.tutorial"), run: () => tutorial.open() },
      { id: "lineage", group: "Views", label: i18n.t("palette.lineage"), run: () => ui.openView("lineage") },
      { id: "dial", group: "Settings", label: i18n.t("palette.dial"), hint: key("openDial"), run: () => (ui.dialOpen = true) },
      { id: "history", group: "Settings", label: i18n.t("palette.history"), run: () => (reversible.historyOpen = true) },
      ...(i18n.availableLocales.length > 1
        ? i18n.availableLocales.map((l) => ({ id: `lang-${l}`, group: "Settings", label: i18n.t("palette.language", { lang: i18n.t(`prefs.lang.${l}`) }), hint: i18n.locale === l ? "current" : undefined, run: () => i18n.setLocale(l) }))
        : []),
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
      out.push({ id: "open-in-terminal", group: "Handoff", label: "Open in terminal", run: () => void openInTerminal(active, cursor) });
    }
    for (const p of daemon.state.projects) {
      out.push({ id: `proj-${p.id}`, group: "Switch project", label: p.name, hint: p.id === active ? "current" : undefined, run: () => daemon.selectProject(p.id) });
    }
    for (const hit of contextHits) {
      const providerHint = [hit.provider_instance_id, hit.model].filter(Boolean).join("/") || hit.project_id;
      out.push({
        id: `ctx-${hit.context_ref}`,
        group: "Context history",
        label: hit.snippet.slice(0, 96),
        hint: providerHint,
        keywords: `${searchInput} ${hit.project_id} ${hit.thread_key} ${hit.snippet}`,
        run: () => {
          if (hit.project_id && hit.project_id !== "_none") {
            daemon.selectProject(hit.project_id);
          }
          ui.openView("activity");
        },
      });
    }
    return out;
  });

  const groups = $derived([...new Set(items.map((i) => i.group))]);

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

<Dialog.Root
  bind:open={ui.paletteOpen}
  onOpenChange={(open) => {
    if (open) {
      ui.rememberFocus();
    } else {
      ++searchSeq;
      searchInput = "";
      contextHits = [];
    }
  }}
>
  <Dialog.Portal>
    <Dialog.Overlay class="fixed inset-0 z-40 bg-scrim" />
    <Dialog.Content
      onCloseAutoFocus={(e) => {
        // Escape / selection returns focus to exactly where it was before ⌘K.
        if (ui.restoreFocus()) e.preventDefault();
      }}
      class="pop-surface fixed top-[14%] left-1/2 z-50 w-[560px] max-w-[90vw] -translate-x-1/2 overflow-hidden">
      <Dialog.Title class="sr-only">Command palette</Dialog.Title>
      <Command.Root class="flex flex-col" label="Command palette" filter={(value, search, keywords) => Math.max(fuzzyScore(search, value), keywordScore(search, keywords))}>
        <Command.Input {...plainText} bind:value={searchInput} class="h-11 border-b border-line bg-transparent px-4 text-sm outline-none placeholder:text-faint" placeholder="Type a command, project or setting…" />
        <Command.List class="max-h-[22rem] overflow-y-auto p-1.5">
          <Command.Viewport>
            <Command.Empty class="px-3 py-8 text-center text-[13px] text-muted">Nothing matches that.</Command.Empty>
            {#each groups as group (group)}
              <Command.Group>
                <Command.GroupHeading class="px-2.5 pt-2.5 pb-1 text-xs font-medium text-faint">{group}</Command.GroupHeading>
                <Command.GroupItems>
                  {#each items.filter((i) => i.group === group) as item (item.id)}
                    <Command.Item data-testid="palette-item-{item.id}" value={`${group} ${item.label}`} keywords={item.keywords?.split(" ") ?? []} onSelect={() => run(item)} class="flex h-8 cursor-default items-center rounded-control px-2.5 text-[13px] data-selected:bg-active">
                      <span class="min-w-0 truncate">{item.label}</span>
                      {#if item.hint}<span class="ms-auto shrink-0 ps-3 font-mono text-2xs text-faint">{item.hint}</span>{/if}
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
