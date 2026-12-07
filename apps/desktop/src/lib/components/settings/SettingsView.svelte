<!--
  Settings: the single home for every configuration surface (visual system
  §5.5). A two-level list on the left (section → page) and one short page on
  the right; the map lives in `lib/settings/pages.ts`.

  This file only decides which existing panel a page mounts. The panels keep
  their own logic; the larger ones take a `page` prop so they render one part
  at a time instead of one long scroll.
-->
<script lang="ts">
  import { plainText } from "../../text-entry";
  import { version } from "../../../../package.json";
  import { i18n } from "../../i18n/i18n.svelte";
  import { tutorial } from "../../stores/tutorial.svelte";
  import { searchSettings, settingsSection, settingsSections, type SettingsSectionDef, type SettingsSectionId } from "../../settings/pages";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import AutonomyDial from "../canvas/AutonomyDial.svelte";
  import ConnectorsView from "../connectors/ConnectorsView.svelte";
  import PreferencesView from "../prefs/PreferencesView.svelte";
  import TammaAiPanel from "../prefs/TammaAiPanel.svelte";
  import WebDecisionsPanel from "../prefs/WebDecisionsPanel.svelte";
  import GithubAppPanel from "./GithubAppPanel.svelte";
  import LegalLinks from "../legal/LegalLinks.svelte";
  import Icon from "../primitives/Icon.svelte";
  import AgentsMessagingSection from "../views/AgentsMessagingSection.svelte";
  import ConfigStudio from "../views/ConfigStudio.svelte";
  import KeybindingsEditor from "../views/KeybindingsEditor.svelte";
  import DevicesSettingsPanel from "./DevicesSettingsPanel.svelte";
  import EnvironmentsPanel from "./EnvironmentsPanel.svelte";
  import NetHostsPanel from "./NetHostsPanel.svelte";
  import DesignBudgetPanel from "./DesignBudgetPanel.svelte";
  import LocalServerSetting from "./LocalServerSetting.svelte";
  import CliInstallPanel from "./CliInstallPanel.svelte";
  import FastDecisionsPanel from "./FastDecisionsPanel.svelte";
  import ProjectsSection from "./ProjectsSection.svelte";
  import PromptsPanel from "./PromptsPanel.svelte";
  import ProvidersSettingsPanel from "./ProvidersSettingsPanel.svelte";
  import RolesPanel from "./RolesPanel.svelte";
  import ServiceDetails from "./ServiceDetails.svelte";
  import StoragePanel from "./StoragePanel.svelte";
  import UpdatesPanel from "./UpdatesPanel.svelte";

  /** Pages served by the configuration studio; one instance renders them all, so its draft carries across. */
  const STUDIO_PAGES = {
    "providers/fallback": "fallback",
    "agents/approvals": "approvals",
    "advanced/presets": "presets",
    "advanced/file": "file",
    "advanced/layers": "layers",
    "advanced/assistant": "assistant",
  } as const;
  type StudioKey = keyof typeof STUDIO_PAGES;

  /** Panels that already carry their own title row; Settings adds only the breadcrumb above them. */
  const OWN_HEADING = new Set(["providers/accounts", "devices/devices", "devices/connection"]);
  /** How wide the page's own layout is, so the heading lines up with it. */
  const WIDTH: Partial<Record<SettingsSectionId, string>> = {
    providers: "max-w-5xl",
    connectors: "max-w-5xl",
    advanced: "max-w-5xl",
    devices: "max-w-3xl",
    keybindings: "max-w-2xl",
  };
  /** Pages whose own layout is wider or narrower than the rest of their section. */
  const PAGE_WIDTH: Partial<Record<string, string>> = {
    "agents/fast-decisions": "max-w-3xl",
    "agents/roles": "max-w-5xl",
    "advanced/cli": "max-w-[44rem]",
  };
  const GROUPS = ["Work", "App", "Advanced"] as const;

  let query = $state("");

  const sections = $derived(settingsSections(i18n.experimental));
  const section = $derived(settingsSection(ui.settingsSection, i18n.experimental));
  const page = $derived(section.pages.find((p) => p.id === ui.settingsPage) ?? section.pages[0]!);
  const key = $derived(`${section.id}/${page.id}`);
  const studioPage = $derived(key in STUDIO_PAGES ? STUDIO_PAGES[key as StudioKey] : undefined);
  const width = $derived(studioPage ? "max-w-5xl" : (PAGE_WIDTH[key] ?? WIDTH[section.id] ?? "max-w-[44rem]"));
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

    <nav class="flex min-h-0 flex-1 flex-col gap-2 overflow-y-auto" aria-label="Settings navigation">
      {#if query.trim()}
        <!-- Search jumps straight to a page. -->
        <div class="flex flex-col gap-px" data-testid="settings-search-results">
          {#each hits as hit (`${hit.section}/${hit.page}`)}
            <button
              type="button"
              class="nav-row !h-auto min-h-8 flex-col !items-start !gap-0 py-1"
              onkeydown={moveFocus}
              data-testid="settings-hit-{hit.section}-{hit.page}"
              onclick={() => pick(hit)}
            >
              <span class="truncate text-[13px] font-medium text-fg">{hit.pageLabel}</span>
              {#if hit.pageLabel !== hit.sectionLabel}<span class="truncate text-2xs text-faint">{hit.sectionLabel}</span>{/if}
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
              <button
                type="button"
                class="nav-row font-medium"
                onkeydown={moveFocus}
                data-active={active && !multi}
                aria-current={active && !multi ? "page" : undefined}
                aria-expanded={multi ? active : undefined}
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
                {#if multi}<Icon name="chevronRight" size={12} class="shrink-0 text-faint transition-transform duration-150 {active ? 'rotate-90' : ''}" />{/if}
              </button>
              {#if active && multi}
                <ul class="mb-1 flex flex-col gap-px ps-[1.4375rem]" aria-label="{s.label} pages">
                  {#each s.pages as p (p.id)}
                    {@const current = ui.settingsPage === p.id}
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
    </header>

    <div class="min-h-0 flex-1 overflow-y-auto" data-testid="settings-page-body">
      <!-- Mounted for the whole Settings visit so an unapplied draft survives a look at another page. -->
      <div hidden={!studioPage}><ConfigStudio page={studioPage ?? "presets"} /></div>

      {#if studioPage}
        <!-- rendered above -->
      {:else if key === "advanced/cli"}
        <CliInstallPanel />
      {:else if key === "agents/fast-decisions"}
        <FastDecisionsPanel />
      {:else if key === "providers/accounts"}
        <ProvidersSettingsPanel />
      {:else if key === "agents/roles"}
        <RolesPanel />
      {:else if section.id === "git"}
        <ProjectsSection show={page.id === "worktrees" ? "worktrees" : "projects"} />
      {:else if section.id === "connectors"}
        <ConnectorsView />
      {:else if key === "agents/autonomy"}
        <div class="mx-auto flex max-w-[44rem] flex-col gap-3 px-6 pb-6" data-testid="settings-autonomy">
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
        </div>
      {:else if key === "agents/environments"}
        <EnvironmentsPanel />
      {:else if key === "agents/net-hosts"}
        <NetHostsPanel />
        <div class="mx-auto flex max-w-[44rem] flex-col px-6 pb-6"><LocalServerSetting /></div>
      {:else if key === "agents/design-budget"}
        <DesignBudgetPanel />
      {:else if key === "agents/prompts"}
        <PromptsPanel />
      {:else if key === "agents/messaging"}
        <div class="mx-auto flex max-w-[44rem] flex-col gap-4 px-6 pb-6"><AgentsMessagingSection /></div>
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
            <button type="button" class="font-medium text-accent underline underline-offset-2" onclick={() => go({ section: "providers", page: "accounts" })} data-testid="tamma-ai-providers-link">Providers</button>.
          </div>
          <TammaAiPanel />
          <WebDecisionsPanel />
          <GithubAppPanel />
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
