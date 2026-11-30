<script lang="ts">
  import { version } from "../../../../package.json";
  import { i18n } from "../../i18n/i18n.svelte";
  import UpdatesPanel from "./UpdatesPanel.svelte";
  import ProjectsSection from "./ProjectsSection.svelte";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui, type SettingsSection } from "../../stores/ui.svelte";
  import Icon, { type IconName } from "../primitives/Icon.svelte";
  import ConnectorsView from "../connectors/ConnectorsView.svelte";
  import PreferencesView from "../prefs/PreferencesView.svelte";
  import TammaAiPanel from "../prefs/TammaAiPanel.svelte";
  import ConfigStudio from "../views/ConfigStudio.svelte";
  import KeybindingsEditor from "../views/KeybindingsEditor.svelte";
  import DevicesSettingsPanel from "./DevicesSettingsPanel.svelte";
  import ProvidersSettingsPanel from "./ProvidersSettingsPanel.svelte";

  interface NavItem {
    id: SettingsSection;
    label: string;
    icon: IconName;
    keywords: string;
  }

  interface NavGroup {
    heading: string;
    items: NavItem[];
  }

  let query = $state("");

  const groups = $derived<NavGroup[]>([
    {
      heading: "General",
      items: [
        { id: "providers", label: "Providers", icon: "cpu", keywords: "subscriptions claude code codex gemini cli local models" },
        { id: "general", label: "General & Appearance", icon: "sun", keywords: "updates appearance theme dark light high contrast language locale close background quit" },
        { id: "projects", label: "Projects", icon: "branch", keywords: "repositories git branches workspace worktrees" },
        { id: "devices", label: i18n.t("devices.nav"), icon: "smartphone", keywords: "mobile phone companion qr pair remote lan relay saqr" },
        { id: "notifications", label: "Notifications", icon: "message", keywords: "announcements screen reader verbosity accessibility" },
        { id: "routing", label: "Advanced", icon: "sliders", keywords: "models routing configuration presets failover autonomy toml roles" },
        { id: "about", label: "About", icon: "info", keywords: "desktop version daemon tammad" },
      ],
    },
    {
      heading: "Tools",
      items: [
        { id: "keybindings", label: "Keyboard shortcuts", icon: "command", keywords: "keybindings shortcuts hotkeys keyboard" },
        { id: "connectors", label: "Connectors", icon: "branch", keywords: "github gitlab gitea linear jira sync stacks publish" },
      ],
    },
    {
      heading: "Account",
      items: [{ id: "tamma-ai", label: "Tamma AI", icon: "sparkles", keywords: "account sign in cloud workflow" }],
    },
  ]);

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

  const filteredGroups = $derived.by(() => {
    const q = query.trim().toLowerCase();
    if (!q) return groups;
    return groups
      .map((g) => ({
        ...g,
        items: g.items.filter((i) => i.label.toLowerCase().includes(q) || i.keywords.includes(q)),
      }))
      .filter((g) => g.items.length > 0);
  });
</script>

<div class="flex h-full min-h-0" data-testid="settings-hub">
  <aside class="flex w-52 shrink-0 flex-col border-e border-line bg-chrome p-2.5" aria-label="Settings sections">
    <div class="relative mb-3">
      <Icon name="search" size={13} class="pointer-events-none absolute top-1/2 start-2.5 -translate-y-1/2 text-faint" />
      <input
        type="search"
        class="field !h-8 !ps-8 text-xs"
        placeholder="Filter settings…"
        aria-label="Filter settings"
        bind:value={query}
        data-testid="settings-search"
      />
    </div>

    <nav class="flex min-h-0 flex-1 flex-col gap-3 overflow-y-auto" aria-label="Settings navigation">
      {#each filteredGroups as group (group.heading)}
        <div class="flex flex-col gap-px">
          <p class="eyebrow flex h-7 items-center px-2">{group.heading}</p>
          {#each group.items as item (item.id)}
            {@const active = ui.settingsSection === item.id}
            <button
              type="button"
              class="nav-row"
              onkeydown={moveFocus}
              aria-current={active ? "page" : undefined}
              data-testid="settings-nav-{item.id}"
              onclick={() => ui.setSettingsSection(item.id)}
            >
              <Icon name={item.icon} size={15} stroke={1.75} class="shrink-0" />
              <span class="min-w-0 flex-1 truncate">{item.label}</span>
              {#if item.id === "devices" && daemon.pendingPairingCount > 0}
                <span class="rounded-full bg-accent px-1.5 py-0.5 font-mono text-[10px] font-semibold text-on-accent" data-testid="devices-nav-badge">
                  {daemon.pendingPairingCount}
                </span>
              {/if}
            </button>
          {/each}
        </div>
      {:else}
        <p class="px-2 text-xs text-muted">No matching settings.</p>
      {/each}
    </nav>
  </aside>

  <div class="min-h-0 min-w-0 flex-1 overflow-y-auto" data-testid="settings-content" data-section={ui.settingsSection}>
    {#if ui.settingsSection === "providers"}
      <ProvidersSettingsPanel />
    {:else if ui.settingsSection === "projects"}
      <ProjectsSection />
    {:else if ui.settingsSection === "devices"}
      <DevicesSettingsPanel />
    {:else if ui.settingsSection === "notifications"}
      <PreferencesView notifications />
    {:else if ui.settingsSection === "about"}
      <section class="mx-auto flex max-w-[44rem] flex-col gap-4 p-6">
        <h2 class="text-base font-semibold">About Tamma</h2>
        <dl class="card divide-y divide-line text-[13px]">
          <div class="flex items-center justify-between gap-4 px-4 py-3"><dt class="text-muted">App version</dt><dd class="font-mono text-xs">{version}</dd></div>
          <div class="flex items-center justify-between gap-4 px-4 py-3"><dt class="text-muted">Background service</dt><dd class="font-mono text-xs">{daemon.state.live?.daemon?.version ?? "Not running"}</dd></div>
        </dl>
      </section>
    {:else if ui.settingsSection === "routing"}
      <ConfigStudio />
    {:else if ui.settingsSection === "connectors"}
      <ConnectorsView />
    {:else if ui.settingsSection === "keybindings"}
      <KeybindingsEditor />
    {:else if ui.settingsSection === "tamma-ai"}
      <div class="mx-auto flex max-w-[44rem] flex-col gap-4 p-6">
        <div class="rounded-card bg-surface-2 px-4 py-3 text-xs leading-relaxed text-muted">
          Tamma AI is an optional online service that plans how work gets split up. The work itself still runs on this computer through your own accounts, set up under
          <button type="button" class="font-medium text-accent underline underline-offset-2" onclick={() => ui.setSettingsSection("providers")}>Providers</button>.
        </div>
        <TammaAiPanel />
      </div>
    {:else}
      <div class="mx-auto -mb-2 max-w-[44rem] px-6 pt-6"><UpdatesPanel /></div>
      <PreferencesView />
    {/if}
  </div>
</div>
