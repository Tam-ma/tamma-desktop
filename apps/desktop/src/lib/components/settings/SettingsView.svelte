<!--
  Unified T3-Code-style Settings hub: left sidebar navigation with live section
  search and clear grouped categories (AI & Agents, Preferences, Optional Cloud),
  and the active section panel on the right. Every local/BYOK setting — starting
  with AI Providers — is 1 click away without needing a paid Tamma AI account.
-->
<script lang="ts">
  import { daemon } from "../../stores/daemon.svelte";
  import { ui, type SettingsSection } from "../../stores/ui.svelte";
  import Icon, { type IconName } from "../primitives/Icon.svelte";
  import ConnectorsView from "../connectors/ConnectorsView.svelte";
  import PreferencesView from "../prefs/PreferencesView.svelte";
  import TammaAiPanel from "../prefs/TammaAiPanel.svelte";
  import ConfigStudio from "../views/ConfigStudio.svelte";
  import KeybindingsEditor from "../views/KeybindingsEditor.svelte";
  import ProvidersSettingsPanel from "./ProvidersSettingsPanel.svelte";

  interface NavItem {
    id: SettingsSection;
    label: string;
    icon: IconName;
    keywords: string;
    badge?: string | undefined;
  }

  interface NavGroup {
    heading: string;
    items: NavItem[];
  }

  let query = $state("");

  const groups = $derived<NavGroup[]>([
    {
      heading: "AI & Agents",
      items: [
        {
          id: "providers",
          label: "Providers",
          icon: "cpu",
          keywords: "providers claude codex openai anthropic gemini cursor opencode openrouter ollama lmstudio api key byok local models",
          badge: daemon.state.accounts.length > 0 ? String(daemon.state.accounts.length) : undefined,
        },
        {
          id: "routing",
          label: "Models & Routing",
          icon: "sliders",
          keywords: "routing models presets config studio failover autonomy toml roles",
          badge: daemon.pendingProposals.length > 0 ? String(daemon.pendingProposals.length) : undefined,
        },
        {
          id: "connectors",
          label: "Connectors",
          icon: "branch",
          keywords: "connectors github gitlab gitea linear jira sync stacks publish",
        },
      ],
    },
    {
      heading: "Preferences",
      items: [
        {
          id: "general",
          label: "General & Appearance",
          icon: "sun",
          keywords: "appearance theme dark light high contrast language arabic english rtl accessibility verbosity screen reader welcome",
        },
        {
          id: "keybindings",
          label: "Keybindings",
          icon: "command",
          keywords: "keybindings shortcuts hotkeys keyboard",
        },
      ],
    },
    {
      heading: "Optional Cloud",
      items: [
        {
          id: "tamma-ai",
          label: "Tamma AI",
          icon: "sparkles",
          keywords: "tamma ai cloud brain workflow account sign in device",
        },
      ],
    },
  ]);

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
  <aside class="flex w-56 shrink-0 flex-col border-e border-border bg-chrome/60 p-3" aria-label="Settings sections">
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

    <nav class="flex min-h-0 flex-1 flex-col gap-4 overflow-y-auto" aria-label="Settings navigation">
      {#each filteredGroups as group (group.heading)}
        <div class="flex flex-col gap-1">
          <p class="eyebrow px-2">{group.heading}</p>
          {#each group.items as item (item.id)}
            {@const active = ui.settingsSection === item.id}
            <button
              type="button"
              class="flex h-8 w-full items-center gap-2 rounded-lg px-2.5 text-start text-[12.5px] font-medium transition-colors {active ? 'bg-active text-fg' : 'text-muted hover:bg-hover hover:text-fg'}"
              aria-current={active ? "page" : undefined}
              data-testid="settings-nav-{item.id}"
              onclick={() => ui.setSettingsSection(item.id)}
            >
              <Icon name={item.icon} size={14} class={active ? "text-accent-2" : "text-faint"} />
              <span class="min-w-0 flex-1 truncate">{item.label}</span>
              {#if item.badge}
                <span class="rounded-full bg-surface-2 px-1.5 py-0.5 font-mono text-[10px] text-muted tabular-nums">{item.badge}</span>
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
    {:else if ui.settingsSection === "routing"}
      <ConfigStudio />
    {:else if ui.settingsSection === "connectors"}
      <ConnectorsView />
    {:else if ui.settingsSection === "keybindings"}
      <KeybindingsEditor />
    {:else if ui.settingsSection === "tamma-ai"}
      <div class="mx-auto flex max-w-3xl flex-col gap-4 p-5">
        <div class="rounded-lg border border-border bg-surface-2 px-3.5 py-2.5 text-xs text-muted">
          Tamma AI is the optional cloud Workflow Brain for orchestration playbooks. Every run still executes locally through your own AI accounts configured under
          <button type="button" class="font-medium text-accent-2 underline" onclick={() => ui.setSettingsSection("providers")}>Providers</button>.
        </div>
        <TammaAiPanel />
      </div>
    {:else}
      <PreferencesView />
    {/if}
  </div>
</div>
