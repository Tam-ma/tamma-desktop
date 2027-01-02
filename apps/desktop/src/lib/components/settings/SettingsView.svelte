<!--
  Settings: the single home for every configuration surface (visual system
  §5.5). A two-level list on the left (section → page) and one short page on
  the right; the map lives in `lib/settings/pages.ts`.

  This file only decides which existing panel a page mounts. The panels keep
  their own logic; the larger ones take a `page` prop so they render one part
  at a time instead of one long scroll. Every setting lives on exactly one page
  (`pages.ts` lists them); search finds single settings across all pages.

  After T3 Code's settings (apps/web/src/components/settings/): the sidebar
  keeps every sub-page visible (SettingsSidebarNav.tsx), search ranks single
  settings (settingsSearch.ts `searchSettings`), and arrow keys move between
  rows (settingsSectionNavigation.ts).
-->
<script lang="ts">
  import { tick } from "svelte";
  import { plainText } from "../../text-entry";
  import { version } from "../../../../package.json";
  import { i18n } from "../../i18n/i18n.svelte";
  import { tutorial } from "../../stores/tutorial.svelte";
  import { searchSettings, settingsSection, settingsSections, type SettingsSectionDef, type SettingsSectionId } from "../../settings/pages";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import AutonomyDial from "../canvas/AutonomyDial.svelte";
  import ConnectorsView from "../connectors/ConnectorsView.svelte";
  import McpServersPanel from "../connectors/McpServersPanel.svelte";
  import PreferencesView from "../prefs/PreferencesView.svelte";
  import TammaAiPanel from "../prefs/TammaAiPanel.svelte";
  import WebDecisionsPanel from "../prefs/WebDecisionsPanel.svelte";
  import GithubAppPanel from "./GithubAppPanel.svelte";
  import LegalLinks from "../legal/LegalLinks.svelte";
  import Icon from "../primitives/Icon.svelte";
  import AgentsMessagingSection from "../views/AgentsMessagingSection.svelte";
  import ConfigStudio from "../views/ConfigStudio.svelte";
  import KeybindingsEditor from "../views/KeybindingsEditor.svelte";
  import LegacyImportSection from "../views/LegacyImportSection.svelte";
  import BuiltInLevels from "./BuiltInLevels.svelte";
  import RequirementsQuestionsSetting from "./RequirementsQuestionsSetting.svelte";
  import DevicesSettingsPanel from "./DevicesSettingsPanel.svelte";
  import EnvironmentsPanel from "./EnvironmentsPanel.svelte";
  import NetHostsPanel from "./NetHostsPanel.svelte";
  import DesignBudgetPanel from "./DesignBudgetPanel.svelte";
  import InstallHostsSetting from "./InstallHostsSetting.svelte";
  import LocalServerSetting from "./LocalServerSetting.svelte";
  import CliInstallPanel from "./CliInstallPanel.svelte";
  import FastDecisionsPanel from "./FastDecisionsPanel.svelte";
  import ProjectsSection from "./ProjectsSection.svelte";
  import PromptsPanel from "./PromptsPanel.svelte";
  import ProvidersSettingsPanel from "./ProvidersSettingsPanel.svelte";
  import RolesPanel from "./RolesPanel.svelte";
  import ServiceDetails from "./ServiceDetails.svelte";
  import SettingsAskBox from "./SettingsAskBox.svelte";
  import StoragePanel from "./StoragePanel.svelte";
  import UpdatesPanel from "./UpdatesPanel.svelte";

  /** Pages served by the configuration studio; one instance renders them all, so its draft carries across. */
  const STUDIO_PAGES = {
    "ai-accounts/fallback": "fallback",
    "automation/autonomy": "presets",
    "automation/approvals": "approvals",
    "advanced/file": "file",
    "advanced/layers": "layers",
  } as const;
  type StudioKey = keyof typeof STUDIO_PAGES;

  /** Panels that already carry their own title row; Settings adds only the breadcrumb above them. */
  const OWN_HEADING = new Set(["ai-accounts/accounts", "devices/devices", "devices/connection"]);
  /** How wide the page's own layout is, so the heading lines up with it. */
  const WIDTH: Partial<Record<SettingsSectionId, string>> = {
    "ai-accounts": "max-w-5xl",
    connectors: "max-w-5xl",
    advanced: "max-w-5xl",
    devices: "max-w-3xl",
    keybindings: "max-w-2xl",
  };
  /** Pages whose own layout is wider or narrower than the rest of their section. */
  const PAGE_WIDTH: Partial<Record<string, string>> = {
    "automation/fast-decisions": "max-w-3xl",
    "ai-accounts/roles": "max-w-5xl",
    "advanced/cli": "max-w-[44rem]",
    "advanced/import": "max-w-[44rem]",
  };
  /** Widths from narrowest to widest, so a section's header can take its widest page's width. */
  const WIDTH_ORDER = ["max-w-2xl", "max-w-[44rem]", "max-w-3xl", "max-w-5xl"];
  const GROUPS = ["Work", "App", "Advanced"] as const;

  let query = $state("");

  const sections = $derived(settingsSections(i18n.experimental));
  const section = $derived(settingsSection(ui.settingsSection, i18n.experimental));
  const page = $derived(section.pages.find((p) => p.id === ui.settingsPage) ?? section.pages[0]!);
  const key = $derived(`${section.id}/${page.id}`);
  const studioPage = $derived(key in STUDIO_PAGES ? STUDIO_PAGES[key as StudioKey] : undefined);
  function pageWidth(sectionId: SettingsSectionId, pageId: string): string {
    const k = `${sectionId}/${pageId}`;
    return k in STUDIO_PAGES ? "max-w-5xl" : (PAGE_WIDTH[k] ?? WIDTH[sectionId] ?? "max-w-[44rem]");
  }
  /**
   * The Describe box, heading and tabs keep one width across a section's pages (its widest page),
   * so moving between tabs never shifts or re-wraps them; each page body keeps its own width.
   */
  const width = $derived(
    section.pages
      .map((p) => pageWidth(section.id, p.id))
      .reduce((a, b) => (WIDTH_ORDER.indexOf(b) > WIDTH_ORDER.indexOf(a) ? b : a)),
  );

  let sidebarNav = $state<HTMLElement | null>(null);
  let tabList = $state<HTMLElement | null>(null);
  // Keep the open page in view in the sidebar, also when it was opened by search or a link.
  $effect(() => {
    void ui.settingsSection;
    void ui.settingsPage;
    void query;
    const el = sidebarNav?.querySelector<HTMLElement>('[aria-current="page"]');
    if (typeof el?.scrollIntoView === "function") el.scrollIntoView({ block: "nearest" });
    // On a narrow window the tab row scrolls sideways; keep the open tab in it.
    const tab = tabList?.querySelector<HTMLElement>('[aria-selected="true"]');
    if (tab && tabList && typeof tabList.scrollTo === "function") {
      const left = tab.offsetLeft - tabList.offsetLeft;
      if (left < tabList.scrollLeft || left + tab.offsetWidth > tabList.scrollLeft + tabList.clientWidth) tabList.scrollTo({ left: Math.max(0, left - 16) });
    }
  });
  const hits = $derived(searchSettings(query, i18n.experimental));

  function go(target: { section: SettingsSectionId; page?: string }): void {
    ui.setSettingsSection(target.section, target.page);
  }

  function pick(target: { section: SettingsSectionId; page: string }): void {
    go(target);
    query = "";
  }

  function moveFocus(event: KeyboardEvent): void {
    if (event.altKey || event.ctrlKey || event.metaKey || !(event.currentTarget instanceof HTMLButtonElement)) return;
    const buttons = Array.from(event.currentTarget.closest("nav")?.querySelectorAll("button") ?? []);
    const index = buttons.indexOf(event.currentTarget);
    const positions: Record<string, number> = {
      ArrowDown: Math.min(index + 1, buttons.length - 1),
      ArrowUp: Math.max(index - 1, 0),
      Home: 0,
      End: buttons.length - 1,
    };
    const next = positions[event.key];
    if (next === undefined) return;
    event.preventDefault();
    buttons[next]?.focus();
  }

  /** WAI-ARIA tabs: arrows move and select, Home/End jump; only the selected tab is a Tab stop. */
  function tabKey(event: KeyboardEvent): void {
    if (event.altKey || event.ctrlKey || event.metaKey) return;
    const pages = section.pages;
    const index = pages.findIndex((p) => p.id === page.id);
    const positions: Record<string, number> = {
      ArrowRight: (index + 1) % pages.length,
      ArrowLeft: (index - 1 + pages.length) % pages.length,
      Home: 0,
      End: pages.length - 1,
    };
    const next = positions[event.key];
    if (next === undefined) return;
    event.preventDefault();
    const target = pages[next]!;
    go({ section: section.id, page: target.id });
    const id = `settings-tab-${section.id}-${target.id}`;
    void tick().then(() => document.getElementById(id)?.focus());
  }

  const inGroup = (group: (typeof GROUPS)[number]): SettingsSectionDef[] => sections.filter((s) => s.group === group);
</script>

<div class="flex h-full min-h-0" data-testid="settings-hub">
  <aside class="flex w-56 shrink-0 flex-col border-e border-line bg-chrome p-2.5" aria-label="Settings sections">
    <div class="relative mb-2">
      <Icon name="search" size={13} class="pointer-events-none absolute top-1/2 start-2.5 -translate-y-1/2 text-faint" />
      <input {...plainText}
        type="search"
        class="field !h-8 !ps-8 text-xs"
        placeholder="Search settings…"
        aria-label="Search settings"
        bind:value={query}
        data-testid="settings-search"
      />
    </div>

    <nav class="flex min-h-0 flex-1 flex-col gap-2 overflow-y-auto" aria-label="Settings navigation" bind:this={sidebarNav}>
      {#if query.trim()}
        <!-- Search jumps straight to a page. -->
        <div class="flex flex-col gap-px" data-testid="settings-search-results">
          {#each hits as hit (`${hit.section}/${hit.page}/${hit.setting?.key ?? ""}`)}
            <button
              type="button"
              class="nav-row !h-auto min-h-8 flex-col !items-start !gap-0 py-1"
              onkeydown={moveFocus}
              data-testid={hit.setting ? `settings-hit-${hit.section}-${hit.page}-${hit.setting.key}` : `settings-hit-${hit.section}-${hit.page}`}
              onclick={() => pick(hit)}
            >
              <span class="truncate text-[13px] font-medium text-fg">{hit.setting?.label ?? hit.pageLabel}</span>
              <span class="truncate text-2xs text-faint">{hit.pageLabel === hit.sectionLabel ? hit.sectionLabel : `${hit.sectionLabel} › ${hit.pageLabel}`}</span>
            </button>
          {:else}
            <p class="px-2 py-1 text-xs text-muted">No matching settings.</p>
          {/each}
        </div>
      {:else}
        {#each GROUPS as group (group)}
          <div class="flex flex-col gap-px">
            <p class="eyebrow flex h-6 items-center px-2">{group}</p>
            {#each inGroup(group) as s (s.id)}
              {@const active = ui.settingsSection === s.id}
              {@const multi = s.pages.length > 1}
              <!-- Multi-page sections stay expanded, so every page is always in view. -->
              <button
                type="button"
                class="nav-row font-medium"
                onkeydown={moveFocus}
                data-active={active}
                aria-current={active && !multi ? "page" : undefined}
                data-testid="settings-nav-{s.id}"
                onclick={() => go({ section: s.id })}
              >
                <Icon name={s.icon} size={15} stroke={1.75} class="shrink-0" />
                <span class="min-w-0 flex-1 truncate">{s.label}</span>
                {#if s.id === "devices" && daemon.pendingPairingCount > 0}
                  <span class="grid h-[18px] min-w-[18px] place-items-center rounded-full bg-accent px-1.5 text-2xs leading-none font-semibold text-on-accent tabular-nums" data-testid="devices-nav-badge">
                    {daemon.pendingPairingCount}
                  </span>
                {/if}
              </button>
              {#if multi}
                <ul class="mb-1 flex flex-col gap-px ps-[1.4375rem]" aria-label="{s.label} pages">
                  {#each s.pages as p (p.id)}
                    {@const current = active && ui.settingsPage === p.id}
                    <li>
                      <button
                        type="button"
                        class="nav-row !h-7 text-xs"
                        onkeydown={moveFocus}
                        data-active={current}
                        aria-current={current ? "page" : undefined}
                        data-testid="settings-page-{s.id}-{p.id}"
                        onclick={() => go({ section: s.id, page: p.id })}
                      >
                        <span class="min-w-0 flex-1 truncate">{p.label}</span>
                        {#if p.badge}
                          <span class="shrink-0 rounded-full bg-surface-2 px-1.5 py-0.5 text-[10px] leading-none font-medium text-muted">
                            {p.badge}
                          </span>
                        {/if}
                      </button>
                    </li>
                  {/each}
                </ul>
              {/if}
            {/each}
          </div>
        {/each}
      {/if}
    </nav>
    <!-- Always in reach from every settings page. -->
    <LegalLinks links={["privacy", "terms"]} place="settings" class="mt-2 border-t border-line px-2 pt-2" />
  </aside>

  <div class="flex min-h-0 min-w-0 flex-1 flex-col" data-testid="settings-content" data-section={section.id} data-page={page.id}>
    <div class="mx-auto w-full shrink-0 px-6 pt-4 {width}"><SettingsAskBox /></div>
    <header class="mx-auto w-full shrink-0 px-6 pt-5 {OWN_HEADING.has(key) ? 'pb-2' : 'pb-4'} {width}" data-testid="settings-page-header">
      <nav class="flex items-center gap-1 text-xs text-faint" aria-label="Breadcrumb">
        <span>{section.label}</span>
        {#if section.pages.length > 1}
          <Icon name="chevronRight" size={11} class="shrink-0 rtl:-scale-x-100" />
          <span class="text-muted" aria-current="page">{page.label}</span>
        {/if}
      </nav>
      {#if !OWN_HEADING.has(key)}
        <div class="mt-1 flex flex-wrap items-center gap-2">
          <h2 class="text-base font-semibold" data-testid="settings-page-title">{page.label}</h2>
          {#if page.badge}
            <span class="rounded-full bg-surface-2 px-2 py-0.5 text-2xs font-medium text-muted" data-testid="settings-page-badge">
              {page.badge}
            </span>
          {/if}
        </div>
        <p class="mt-0.5 text-xs text-muted">{page.summary}</p>
      {/if}
      {#if section.pages.length > 1}
        <!-- Every page of the section, as tabs at the top of the page body. -->
        <div class="mt-3 flex flex-nowrap gap-1 overflow-x-auto shadow-[inset_0_-1px_0_var(--color-line)] [scrollbar-width:none]" role="tablist" aria-label="{section.label} pages" data-testid="settings-tabs" bind:this={tabList}>
          {#each section.pages as p (p.id)}
            {@const current = p.id === page.id}
            <button
              type="button"
              role="tab"
              id="settings-tab-{section.id}-{p.id}"
              aria-selected={current}
              aria-controls="settings-page-body"
              tabindex={current ? 0 : -1}
              class="shrink-0 border-b-2 px-2.5 pb-1.5 text-xs font-medium whitespace-nowrap {current ? 'border-accent text-fg' : 'border-transparent text-muted hover:text-fg'}"
              data-testid="settings-tab-{section.id}-{p.id}"
              onclick={() => go({ section: section.id, page: p.id })}
              onkeydown={tabKey}
            >
              {p.label}
            </button>
          {/each}
        </div>
      {/if}
    </header>

    <div
      class="min-h-0 flex-1 overflow-y-auto"
      id="settings-page-body"
      role={section.pages.length > 1 ? "tabpanel" : undefined}
      aria-labelledby={section.pages.length > 1 ? `settings-tab-${section.id}-${page.id}` : undefined}
      data-testid="settings-page-body"
    >
      {#if key === "automation/autonomy"}
        <div class="mx-auto flex max-w-5xl flex-col gap-3 px-6 pb-4" data-testid="settings-autonomy">
          <section class="card flex flex-wrap items-center justify-between gap-x-6 gap-y-3 p-4">
            <div class="min-w-0 flex-1 basis-64">
              <p class="text-[13px] font-medium">Autonomy level</p>
              <p class="mt-0.5 text-xs leading-relaxed text-muted">{i18n.t("dial.help")}</p>
            </div>
            <AutonomyDial surface="settings" />
          </section>
          <p class="px-1 text-xs leading-relaxed text-muted">
            {i18n.t("dial.min")} · {i18n.t("dial.max")}. The Autonomy control in the status bar changes this same value.
          </p>
          <section class="card flex flex-wrap items-center justify-between gap-x-6 gap-y-3 p-4" data-testid="settings-tutorial">
            <div class="min-w-0 flex-1 basis-64">
              <p class="text-[13px] font-medium">{i18n.t("tutorial.settings.title")}</p>
              {#if tutorial.status}
                <p class="mt-0.5 text-xs leading-relaxed text-muted">{i18n.t(tutorial.status.completed ? "tutorial.settings.done" : "tutorial.settings.paused")}</p>
              {:else}
                <p class="mt-0.5 text-xs leading-relaxed text-muted" role="status">{i18n.t("tutorial.settings.loading")}</p>
              {/if}
            </div>
            <button type="button" class="btn btn-sm" data-testid="settings-tutorial-open" disabled={!tutorial.status} onclick={() => tutorial.open()}>
              <Icon name="shield" size={13} />{i18n.t(tutorial.status?.completed ? "tutorial.settings.review" : "tutorial.settings.start")}
            </button>
          </section>
          <RequirementsQuestionsSetting />
          <BuiltInLevels />
        </div>
      {/if}

      <!-- Mounted for the whole Settings visit so an unapplied draft survives a look at another page. -->
      <div hidden={!studioPage}><ConfigStudio page={studioPage ?? "presets"} /></div>

      {#if studioPage}
        <!-- rendered above -->
      {:else if key === "advanced/cli"}
        <CliInstallPanel />
      {:else if key === "advanced/import"}
        <div class="mx-auto flex max-w-[44rem] flex-col gap-4 px-6 pb-6"><LegacyImportSection /></div>
      {:else if key === "automation/fast-decisions"}
        <FastDecisionsPanel />
      {:else if key === "ai-accounts/accounts"}
        <ProvidersSettingsPanel />
      {:else if key === "ai-accounts/roles"}
        <!-- Roles is the one place that ranks accounts and models for each kind of work. -->
        <RolesPanel />
      {:else if section.id === "projects"}
        <ProjectsSection show={page.id === "worktrees" ? "worktrees" : "projects"} />
      {:else if key === "connectors/mcp-servers"}
        <McpServersPanel />
      {:else if section.id === "connectors"}
        <ConnectorsView />
      {:else if key === "automation/messaging"}
        <div class="mx-auto flex max-w-[44rem] flex-col gap-4 px-6 pb-6"><AgentsMessagingSection /></div>
      {:else if key === "automation/environments"}
        <EnvironmentsPanel />
      {:else if key === "automation/net-hosts"}
        <NetHostsPanel />
        <div class="mx-auto flex max-w-[44rem] flex-col gap-3 px-6 pb-6">
          <InstallHostsSetting />
          <LocalServerSetting />
        </div>
      {:else if key === "automation/design-budget"}
        <DesignBudgetPanel />
      {:else if key === "automation/prompts"}
        <PromptsPanel />
      {:else if section.id === "devices"}
        <DevicesSettingsPanel page={page.id === "connection" ? "connection" : "devices"} />
      {:else if section.id === "notifications"}
        <PreferencesView page="notifications" />
      {:else if section.id === "updates"}
        <div class="mx-auto flex max-w-[44rem] flex-col gap-4 px-6 pb-6"><UpdatesPanel /></div>
      {:else if section.id === "appearance"}
        <PreferencesView page={page.id === "window" ? "window" : "theme"} />
      {:else if section.id === "keybindings"}
        <KeybindingsEditor />
      {:else if section.id === "storage"}
        <StoragePanel />
      {:else if section.id === "tamma-ai"}
        <div class="mx-auto flex max-w-[44rem] flex-col gap-4 px-6 pb-6">
          <div class="rounded-card bg-surface-2 px-4 py-3 text-xs leading-relaxed text-muted">
            Tamma AI is an optional online service that plans how work gets split up. The work itself still runs on this computer through your own accounts, set up under
            <button type="button" class="font-medium text-accent underline underline-offset-2" onclick={() => go({ section: "ai-accounts", page: "accounts" })} data-testid="tamma-ai-providers-link">AI accounts</button>.
          </div>
          <TammaAiPanel page={page.id === "planning" ? "planning" : "connection"} />
          {#if page.id !== "planning"}
            <!-- The account's opt-ins: decisions on the web (hosted Lawh) and GitHub updates. -->
            <WebDecisionsPanel />
            <GithubAppPanel />
          {/if}
        </div>
      {:else}
        <section class="mx-auto flex max-w-[44rem] flex-col gap-4 px-6 pb-6" data-testid="settings-about">
          <dl class="card divide-y divide-line text-[13px]">
            <div class="flex items-center justify-between gap-4 px-4 py-3"><dt class="text-muted">Version</dt><dd class="font-mono text-xs">{version}</dd></div>
          </dl>
          <!-- For support only: the version of the part of Tamma that runs the work. -->
          <details class="px-1 text-xs text-muted" data-testid="about-details">
            <summary class="cursor-pointer select-none" aria-label="Details" data-testid="about-details-toggle">Details</summary>
            <p class="mt-1.5 font-mono">app {version} · core {daemon.state.live?.daemon?.version ?? "not running"}</p>
            <ServiceDetails />
          </details>
          <LegalLinks links={["privacy", "terms"]} place="about" class="px-1" />
        </section>
      {/if}
    </div>
  </div>
</div>
