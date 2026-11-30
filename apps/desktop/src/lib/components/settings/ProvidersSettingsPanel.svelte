<!--
  First-class AI Providers configuration panel inside Settings. Works 100%
  locally / BYOK with zero Tamma AI account required: users can add CLI
  subscriptions (Claude Code, Codex, Gemini, Cursor, OpenCode), direct API keys
  (Anthropic, OpenAI, OpenRouter), or local models (Ollama, LM Studio), run
  guided setup / official sign-in, bind API keys or env vars, refresh models,
  sign out, or remove accounts.
-->
<script lang="ts">
  import { obj, s, sOrNull, arr, b, type ProviderCredentialWire } from "../../ipc/daemon-ops";
  import { selectTransport } from "../../ipc/select";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import Icon, { type IconName } from "../primitives/Icon.svelte";
  import ProviderSetup from "../usage/ProviderSetup.svelte";

  interface ProviderCatalogItem {
    driver: string;
    name: string;
    defaultId: string;
    group: "cli" | "api" | "local";
    billing: "subscription" | "api" | "local";
    summary: string;
    defaultEnvVar?: string;
    defaultBaseUrl?: string;
    defaultPlan: string;
    icon: IconName;
  }

  const CATALOG: readonly ProviderCatalogItem[] = [
    {
      driver: "claudeAgent",
      name: "Claude Code",
      defaultId: "claude-main",
      group: "cli",
      billing: "subscription",
      summary: "Claude Pro / Max subscription via the official Claude CLI.",
      defaultPlan: "Claude Pro / Max",
      icon: "cpu",
    },
    {
      driver: "codex",
      name: "Codex (OpenAI)",
      defaultId: "codex-main",
      group: "cli",
      billing: "subscription",
      summary: "ChatGPT Plus / Pro subscription via the official Codex CLI.",
      defaultPlan: "ChatGPT Plus / Pro",
      icon: "cpu",
    },
    {
      driver: "gemini",
      name: "Gemini CLI",
      defaultId: "gemini-main",
      group: "cli",
      billing: "subscription",
      summary: "Google Gemini via the official Gemini CLI.",
      defaultPlan: "Gemini",
      icon: "cpu",
    },
    {
      driver: "cursor",
      name: "Cursor Agent",
      defaultId: "cursor-main",
      group: "cli",
      billing: "subscription",
      summary: "Local Cursor Agent harness.",
      defaultPlan: "Cursor",
      icon: "cpu",
    },
    {
      driver: "opencode",
      name: "OpenCode",
      defaultId: "opencode-main",
      group: "cli",
      billing: "subscription",
      summary: "OpenCode CLI agent with your local provider config.",
      defaultPlan: "OpenCode",
      icon: "cpu",
    },
    {
      driver: "anthropicApi",
      name: "Anthropic API",
      defaultId: "anthropic-api",
      group: "api",
      billing: "api",
      summary: "Direct Anthropic API key (stored in local vault or env var).",
      defaultEnvVar: "ANTHROPIC_API_KEY",
      defaultPlan: "API key",
      icon: "key",
    },
    {
      driver: "openaiApi",
      name: "OpenAI API",
      defaultId: "openai-api",
      group: "api",
      billing: "api",
      summary: "OpenAI or any OpenAI-compatible API endpoint.",
      defaultEnvVar: "OPENAI_API_KEY",
      defaultPlan: "API key",
      icon: "key",
    },
    {
      driver: "openrouter",
      name: "OpenRouter",
      defaultId: "openrouter-api",
      group: "api",
      billing: "api",
      summary: "Multi-vendor models through a single OpenRouter API key.",
      defaultEnvVar: "OPENROUTER_API_KEY",
      defaultPlan: "OpenRouter",
      icon: "key",
    },
    {
      driver: "ollama",
      name: "Ollama (Local)",
      defaultId: "ollama-local",
      group: "local",
      billing: "local",
      summary: "Free, private local models via your local Ollama server.",
      defaultBaseUrl: "http://127.0.0.1:11434",
      defaultPlan: "Local",
      icon: "server",
    },
    {
      driver: "lmstudio",
      name: "LM Studio (Local)",
      defaultId: "lmstudio-local",
      group: "local",
      billing: "local",
      summary: "Free, private local models via LM Studio OpenAI-compatible server.",
      defaultBaseUrl: "http://127.0.0.1:1234/v1",
      defaultPlan: "Local",
      icon: "server",
    },
  ];

  interface RegisteredProvider {
    instanceId: string;
    driver: string;
    displayName: string;
    account: string;
    plan: string;
    billing: "subscription" | "api" | "local";
    state: string;
    models: string[];
    baseUrl: string | null;
    credentialConfigured: boolean;
    credentialEnvVar: string | null;
    generation: number | null;
  }

  function normalizeInstance(raw: unknown): RegisteredProvider | null {
    const o = obj(raw);
    const instanceId = s(o["instance_id"]);
    if (!instanceId) return null;
    const driver = s(o["driver"], "unknown");
    const cfg = obj(o["config"]);
    const rawBilling = s(o["billing"]);
    const billing: "subscription" | "api" | "local" =
      rawBilling === "api" || rawBilling === "local" || rawBilling === "subscription"
        ? rawBilling
        : driver === "ollama" || driver === "lmstudio"
          ? "local"
          : driver === "anthropicApi" || driver === "openaiApi" || driver === "openrouter"
            ? "api"
            : "subscription";
    const models = arr(o["models"]).filter((m): m is string => typeof m === "string");
    const gen = typeof o["generation"] === "number" ? o["generation"] : null;
    return {
      instanceId,
      driver,
      displayName: s(o["display_name"]) || instanceId,
      account: s(o["account"]),
      plan: s(o["plan"]),
      billing,
      state: s(o["state"], "active"),
      models,
      baseUrl: sOrNull(cfg["base_url"]),
      credentialConfigured: b(o["credential_configured"]) || s(o["credential_source"]).length > 0,
      credentialEnvVar: sOrNull(o["credential_env_var"]),
      generation: gen,
    };
  }

  let instances = $state<RegisteredProvider[]>([]);
  let loading = $state(false);
  let loadError = $state<string | null>(null);
  let reconnecting = $state(false);

  // Add-provider workflow state.
  let adding = $state<ProviderCatalogItem | null>(null);
  let catalogOpen = $state(false);
  let draftId = $state("");
  let draftName = $state("");
  let draftAccount = $state("");
  let draftBaseUrl = $state("");
  let draftCredMode = $state<"inline" | "env">("inline");
  let draftApiKey = $state("");
  let draftEnvVar = $state("");
  let submitting = $state(false);
  let formError = $state<string | null>(null);

  // Per-card expanded sections.
  let expandedSetup = $state<string | null>(null);
  let editingCred = $state<string | null>(null);
  let editCredMode = $state<"inline" | "env">("inline");
  let editApiKey = $state("");
  let editEnvVar = $state("");
  let confirmRemove = $state<string | null>(null);
  let actionBusy = $state<string | null>(null);
  let notice = $state<string | null>(null);

  const daemonOffline = $derived(daemon.connection.source === "tammad" && daemon.state.live?.state === "disconnected");

  const catalogByGroup = [
    { id: "cli" as const, title: "CLI subscriptions", note: "Use your existing Claude, ChatGPT/Codex, Gemini, Cursor or OpenCode subscription." },
    { id: "api" as const, title: "API keys (BYOK)", note: "Bring your own API key — stored locally in tammad's vault or read from an env var." },
    { id: "local" as const, title: "Local models (free & offline)", note: "Run completely locally against Ollama or LM Studio." },
  ];

  async function refresh(): Promise<void> {
    if (daemonOffline) {
      instances = [];
      return;
    }
    loading = true;
    loadError = null;
    try {
      const raw = await daemon.request("daemon_call", { op: { op: "provider_account_list", include_removed: false } });
      const list = Array.isArray(raw) ? raw : arr(obj(raw)["accounts"]).length ? arr(obj(raw)["accounts"]) : arr(obj(raw)["instances"]);
      instances = list.map(normalizeInstance).filter((x): x is RegisteredProvider => x !== null);
    } catch (e) {
      loadError = e instanceof Error ? e.message : String(e);
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    void daemon.connection.phase;
    void daemon.state.live?.state;
    if (daemon.connection.phase === "connected" && !daemonOffline) {
      void refresh();
    }
  });

  function uniqueId(base: string): string {
    const taken = new Set(instances.map((i) => i.instanceId.toLowerCase()));
    if (!taken.has(base)) return base;
    for (let n = 2; n < 100; n++) {
      const candidate = `${base}-${n}`;
      if (!taken.has(candidate)) return candidate;
    }
    return `${base}-${Date.now()}`;
  }

  function startAdd(item: ProviderCatalogItem): void {
    adding = item;
    catalogOpen = true;
    draftId = uniqueId(item.defaultId);
    draftName = item.name;
    draftAccount = item.billing === "local" ? "local" : "personal";
    draftBaseUrl = item.defaultBaseUrl ?? "";
    draftCredMode = "inline";
    draftApiKey = "";
    draftEnvVar = item.defaultEnvVar ?? "";
    formError = null;
    notice = null;
  }

  function cancelAdd(): void {
    adding = null;
    formError = null;
    draftApiKey = "";
  }

  async function submitAdd(e: SubmitEvent): Promise<void> {
    e.preventDefault();
    if (!adding) return;
    formError = null;
    const cleanId = draftId.trim().toLowerCase();
    if (!/^[a-z0-9][a-z0-9._-]{0,63}$/.test(cleanId)) {
      formError = "Instance ID must start with a letter or digit and use only lowercase letters, numbers, `.`, `_`, or `-`.";
      return;
    }

    let credential: ProviderCredentialWire | undefined;
    if (adding.billing === "api") {
      if (draftCredMode === "inline") {
        if (!draftApiKey.trim()) {
          formError = "Paste your API key or switch to reading from an environment variable.";
          return;
        }
        credential = { source: "inline", value: draftApiKey.trim() };
      } else {
        if (!draftEnvVar.trim()) {
          formError = "Enter an environment variable name (e.g. ANTHROPIC_API_KEY).";
          return;
        }
        credential = { source: "env", var: draftEnvVar.trim() };
      }
    }

    submitting = true;
    try {
      const registerOp: Extract<import("../../ipc/daemon-ops").DaemonOp, { op: "provider_account_register" }> = {
        op: "provider_account_register",
        instance_id: cleanId,
        driver: adding.driver,
        display_name: draftName.trim() || adding.name,
        plan: adding.defaultPlan,
        billing: adding.billing,
        ...(draftAccount.trim() ? { account: draftAccount.trim() } : {}),
        ...(draftBaseUrl.trim() ? { base_url: draftBaseUrl.trim() } : {}),
        ...(credential ? { credential } : {}),
      };
      await daemon.request("daemon_call", { op: registerOp });
      draftApiKey = "";
      adding = null;
      catalogOpen = false;
      expandedSetup = cleanId;
      notice = `Added ${cleanId}. Run Check setup below to verify connection or sign in.`;
      await refresh();
    } catch (err) {
      formError = err instanceof Error ? err.message : String(err);
    } finally {
      submitting = false;
    }
  }

  function openCredentialEditor(inst: RegisteredProvider): void {
    const meta = CATALOG.find((c) => c.driver === inst.driver);
    editingCred = inst.instanceId;
    editCredMode = inst.credentialEnvVar ? "env" : "inline";
    editApiKey = "";
    editEnvVar = inst.credentialEnvVar ?? meta?.defaultEnvVar ?? "";
    formError = null;
  }

  async function saveCredential(inst: RegisteredProvider): Promise<void> {
    const credential: ProviderCredentialWire | null =
      editCredMode === "inline"
        ? editApiKey.trim()
          ? { source: "inline", value: editApiKey.trim() }
          : null
        : editEnvVar.trim()
          ? { source: "env", var: editEnvVar.trim() }
          : null;
    if (!credential) {
      formError = editCredMode === "inline" ? "Enter an API key." : "Enter an environment variable name.";
      return;
    }
    actionBusy = inst.instanceId;
    formError = null;
    try {
      await daemon.request("daemon_call", {
        op: {
          op: "provider_account_credential_set",
          instance_id: inst.instanceId,
          ...(inst.generation !== null ? { expected_generation: inst.generation } : {}),
          credential,
        },
      });
      editApiKey = "";
      editingCred = null;
      notice = `Updated credential for ${inst.displayName}.`;
      await refresh();
    } catch (err) {
      formError = err instanceof Error ? err.message : String(err);
    } finally {
      actionBusy = null;
    }
  }

  async function signOut(inst: RegisteredProvider): Promise<void> {
    actionBusy = inst.instanceId;
    formError = null;
    try {
      await daemon.request("daemon_call", {
        op: {
          op: "provider_account_signout",
          instance_id: inst.instanceId,
          ...(inst.generation !== null ? { expected_generation: inst.generation } : {}),
        },
      });
      notice = `Signed out ${inst.displayName}.`;
      await refresh();
    } catch (err) {
      formError = err instanceof Error ? err.message : String(err);
    } finally {
      actionBusy = null;
    }
  }

  async function removeInstance(inst: RegisteredProvider): Promise<void> {
    actionBusy = inst.instanceId;
    formError = null;
    try {
      await daemon.request("daemon_call", {
        op: {
          op: "provider_account_remove",
          instance_id: inst.instanceId,
          ...(inst.generation !== null ? { expected_generation: inst.generation } : {}),
        },
      });
      confirmRemove = null;
      if (expandedSetup === inst.instanceId) expandedSetup = null;
      notice = `Removed ${inst.displayName}.`;
      await refresh();
    } catch (err) {
      formError = err instanceof Error ? err.message : String(err);
    } finally {
      actionBusy = null;
    }
  }

  async function reconnectDaemon(): Promise<void> {
    reconnecting = true;
    try {
      await daemon.reconnect(selectTransport());
      await refresh();
    } finally {
      reconnecting = false;
    }
  }

  function billingBadge(bType: RegisteredProvider["billing"]): string {
    return bType === "api" ? "API key (BYOK)" : bType === "local" ? "Local · Free" : "Subscription CLI";
  }

  function stateTone(st: string): string {
    if (st === "active" || st === "ready") return "border-ok/40 bg-ok/12 text-ok";
    if (st === "auth_required" || st === "cooldown") return "border-warn/40 bg-warn/12 text-warn";
    return "border-border text-muted";
  }
</script>

<div class="mx-auto flex max-w-4xl flex-col gap-5 p-5" data-testid="providers-settings">
  <div class="flex flex-wrap items-start gap-3">
    <div class="min-w-0 flex-1">
      <h2 class="text-base font-semibold">AI Providers &amp; Accounts</h2>
      <p class="mt-0.5 text-xs text-muted">
        Connect your own CLI subscriptions, API keys, or local Ollama / LM Studio servers. All agent turns run locally through your own configured providers.
      </p>
    </div>
    <div class="flex items-center gap-2">
      <button type="button" class="btn btn-sm" disabled={loading || daemonOffline} onclick={() => void refresh()}>
        <Icon name="refresh" size={13} />Refresh
      </button>
      <button
        type="button"
        class="btn btn-sm btn-primary"
        disabled={daemonOffline}
        data-testid="add-provider-toggle"
        onclick={() => {
          catalogOpen = !catalogOpen;
          if (!catalogOpen) adding = null;
        }}
      >
        <Icon name="plus" size={13} />Add provider
      </button>
    </div>
  </div>

  {#if daemonOffline}
    <div class="card flex flex-wrap items-center gap-3 border-warn/40 bg-warn/10 p-4 text-xs" role="alert" data-testid="providers-daemon-offline">
      <Icon name="alert" size={16} class="shrink-0 text-warn" />
      <div class="min-w-0 flex-1">
        <p class="font-semibold text-fg">Local daemon (tammad) is offline</p>
        <p class="text-muted">{daemon.state.live?.reason ?? "Start or reconnect tammad to configure AI providers."}</p>
      </div>
      <button type="button" class="btn btn-sm btn-primary" disabled={reconnecting} onclick={() => void reconnectDaemon()}>
        <Icon name="refresh" size={13} />{reconnecting ? "Connecting…" : "Start & reconnect"}
      </button>
    </div>
  {/if}

  {#if notice}
    <div class="flex items-center gap-2 rounded-lg border border-ok/35 bg-ok/10 px-3 py-2 text-xs text-ok" role="status">
      <Icon name="checkCircle" size={14} class="shrink-0" />
      <span class="flex-1">{notice}</span>
      <button type="button" class="icon-btn !size-6" aria-label="Dismiss" onclick={() => (notice = null)}><Icon name="x" size={12} /></button>
    </div>
  {/if}

  {#if loadError || formError}
    <div class="flex items-center gap-2 rounded-lg border border-danger/40 bg-danger/10 px-3 py-2 text-xs text-danger" role="alert">
      <Icon name="alert" size={14} class="shrink-0" />
      <span class="flex-1">{formError ?? loadError}</span>
    </div>
  {/if}

  <!-- Add Provider Form -->
  {#if adding}
    <form class="card flex flex-col gap-3 border-accent/50 p-4" onsubmit={(e) => void submitAdd(e)} data-testid="add-provider-form">
      <div class="flex items-center gap-2">
        <Icon name={adding.icon} size={16} class="text-accent" />
        <h3 class="text-sm font-semibold">Add {adding.name}</h3>
        <span class="chip text-[11px] text-muted">{billingBadge(adding.billing)}</span>
        <button type="button" class="btn btn-sm btn-ghost ms-auto" onclick={cancelAdd}>Cancel</button>
      </div>
      <p class="text-xs text-muted">{adding.summary}</p>

      <div class="grid gap-3 sm:grid-cols-3">
        <label class="flex flex-col gap-1 text-xs">
          <span class="font-medium text-muted">Instance ID</span>
          <input class="field font-mono" type="text" bind:value={draftId} required placeholder={adding.defaultId} data-testid="provider-id-input" />
        </label>
        <label class="flex flex-col gap-1 text-xs">
          <span class="font-medium text-muted">Display name</span>
          <input class="field" type="text" bind:value={draftName} placeholder={adding.name} data-testid="provider-name-input" />
        </label>
        <label class="flex flex-col gap-1 text-xs">
          <span class="font-medium text-muted">Account label</span>
          <input class="field" type="text" bind:value={draftAccount} placeholder="personal / work" />
        </label>
      </div>

      {#if adding.billing === "api"}
        <div class="flex flex-col gap-2 rounded-lg border border-border bg-surface-2 p-3">
          <div class="flex flex-wrap items-center gap-3 text-xs">
            <span class="font-medium">Credential source</span>
            <div class="seg" role="radiogroup" aria-label="Credential source">
              <button type="button" role="radio" aria-checked={draftCredMode === "inline"} onclick={() => (draftCredMode = "inline")}>Paste API key</button>
              <button type="button" role="radio" aria-checked={draftCredMode === "env"} onclick={() => (draftCredMode = "env")}>Environment variable</button>
            </div>
          </div>
          {#if draftCredMode === "inline"}
            <label class="flex flex-col gap-1 text-xs">
              <span class="text-muted">API key (encrypted in local tammad vault, never displayed back)</span>
              <input
                class="field font-mono"
                type="password"
                autocomplete="off"
                bind:value={draftApiKey}
                placeholder="sk-..."
                data-testid="provider-apikey-input"
              />
            </label>
          {:else}
            <label class="flex flex-col gap-1 text-xs">
              <span class="text-muted">Environment variable name read by tammad at launch</span>
              <input class="field font-mono" type="text" bind:value={draftEnvVar} placeholder={adding.defaultEnvVar ?? "OPENAI_API_KEY"} data-testid="provider-envvar-input" />
            </label>
          {/if}
        </div>
      {/if}

      {#if adding.billing === "local" || adding.driver === "openaiApi" || adding.driver === "anthropicApi" || adding.driver === "openrouter"}
        <label class="flex flex-col gap-1 text-xs">
          <span class="font-medium text-muted">
            Endpoint base URL {adding.billing === "local" ? "(local server)" : "(optional — leave blank for official vendor endpoint)"}
          </span>
          <input
            class="field font-mono"
            type="url"
            bind:value={draftBaseUrl}
            placeholder={adding.defaultBaseUrl ?? "https://api.openai.com/v1"}
            data-testid="provider-baseurl-input"
          />
        </label>
      {/if}

      <div class="flex items-center justify-end gap-2 border-t border-border pt-3">
        <button type="button" class="btn btn-sm btn-ghost" onclick={cancelAdd}>Cancel</button>
        <button type="submit" class="btn btn-sm btn-primary" disabled={submitting} data-testid="provider-submit">
          <Icon name="check" size={13} />{submitting ? "Adding…" : "Add provider"}
        </button>
      </div>
    </form>
  {/if}

  <!-- Configured Providers List -->
  <section class="flex flex-col gap-3" aria-label="Configured providers">
    <div class="flex items-center justify-between">
      <h3 class="eyebrow">Configured providers ({instances.length})</h3>
      <button type="button" class="btn btn-sm btn-ghost" onclick={() => ui.setSettingsSection("routing")}>
        <Icon name="sliders" size={13} />Model routing &amp; failover
      </button>
    </div>

    {#if instances.length === 0 && !loading}
      <div class="card flex flex-col items-center gap-2 border-dashed p-6 text-center" data-testid="providers-empty">
        <Icon name="cpu" size={24} class="text-accent" />
        <p class="text-sm font-semibold">No AI providers configured yet</p>
        <p class="max-w-md text-xs text-muted">
          Pick any CLI subscription, API key, or local Ollama / LM Studio server below to start running workflows locally.
        </p>
      </div>
    {:else}
      <div class="flex flex-col gap-3">
        {#each instances as inst (inst.instanceId)}
          <article class="card flex flex-col gap-3 p-4" data-testid="provider-card-{inst.instanceId}">
            <div class="flex flex-wrap items-start gap-3">
              <span class="flex size-9 shrink-0 items-center justify-center rounded-lg bg-surface-2 text-accent">
                <Icon name={inst.billing === "api" ? "key" : inst.billing === "local" ? "server" : "cpu"} size={17} />
              </span>
              <div class="min-w-0 flex-1">
                <div class="flex flex-wrap items-center gap-2">
                  <h4 class="text-sm font-semibold">{inst.displayName}</h4>
                  <span class="font-mono text-[11px] text-faint">{inst.instanceId}</span>
                  <span class="chip text-[11px] {stateTone(inst.state)}">{inst.state}</span>
                  <span class="chip text-[11px] text-muted">{billingBadge(inst.billing)}</span>
                </div>
                <p class="mt-0.5 text-xs text-muted">
                  Driver <span class="font-mono text-fg">{inst.driver}</span>
                  {#if inst.account} · {inst.account}{/if}
                  {#if inst.baseUrl} · <span class="font-mono">{inst.baseUrl}</span>{/if}
                  {#if inst.credentialEnvVar} · env <span class="font-mono">{inst.credentialEnvVar}</span>{/if}
                </p>
              </div>
              <div class="flex flex-wrap items-center gap-1.5">
                <button
                  type="button"
                  class="btn btn-sm"
                  aria-expanded={expandedSetup === inst.instanceId}
                  onclick={() => (expandedSetup = expandedSetup === inst.instanceId ? null : inst.instanceId)}
                >
                  <Icon name="checkCircle" size={13} />{expandedSetup === inst.instanceId ? "Hide setup" : "Setup & sign in"}
                </button>
                {#if inst.billing === "api"}
                  <button type="button" class="btn btn-sm" onclick={() => openCredentialEditor(inst)}>
                    <Icon name="key" size={13} />API key
                  </button>
                {/if}
                <button type="button" class="btn btn-sm btn-ghost" disabled={actionBusy === inst.instanceId} onclick={() => void signOut(inst)}>
                  Sign out
                </button>
                {#if confirmRemove === inst.instanceId}
                  <button type="button" class="btn btn-sm btn-danger" disabled={actionBusy === inst.instanceId} onclick={() => void removeInstance(inst)}>
                    Confirm remove
                  </button>
                  <button type="button" class="btn btn-sm btn-ghost" onclick={() => (confirmRemove = null)}>Cancel</button>
                {:else}
                  <button type="button" class="btn btn-sm btn-ghost text-danger" onclick={() => (confirmRemove = inst.instanceId)}>
                    Remove
                  </button>
                {/if}
              </div>
            </div>

            {#if inst.models.length > 0}
              <div class="flex flex-wrap gap-1.5">
                {#each inst.models.slice(0, 8) as m (m)}
                  <span class="chip bg-surface-2 font-mono text-[11px]">{m}</span>
                {/each}
                {#if inst.models.length > 8}
                  <span class="chip text-[11px] text-muted">+{inst.models.length - 8} more</span>
                {/if}
              </div>
            {/if}

            {#if editingCred === inst.instanceId}
              <div class="flex flex-col gap-2 rounded-lg border border-border bg-surface-2 p-3">
                <div class="flex items-center justify-between gap-2 text-xs">
                  <span class="font-semibold">Update API credential</span>
                  <div class="seg" role="radiogroup" aria-label="Credential mode">
                    <button type="button" role="radio" aria-checked={editCredMode === "inline"} onclick={() => (editCredMode = "inline")}>Paste key</button>
                    <button type="button" role="radio" aria-checked={editCredMode === "env"} onclick={() => (editCredMode = "env")}>Env var</button>
                  </div>
                </div>
                {#if editCredMode === "inline"}
                  <input class="field font-mono" type="password" autocomplete="off" bind:value={editApiKey} placeholder="sk-..." />
                {:else}
                  <input class="field font-mono" type="text" bind:value={editEnvVar} placeholder="OPENAI_API_KEY" />
                {/if}
                <div class="flex justify-end gap-2">
                  <button type="button" class="btn btn-sm btn-ghost" onclick={() => (editingCred = null)}>Cancel</button>
                  <button type="button" class="btn btn-sm btn-primary" disabled={actionBusy === inst.instanceId} onclick={() => void saveCredential(inst)}>
                    Save credential
                  </button>
                </div>
              </div>
            {/if}

            {#if expandedSetup === inst.instanceId}
              <div class="border-t border-border pt-3">
                <ProviderSetup instanceId={inst.instanceId} />
              </div>
            {/if}
          </article>
        {/each}
      </div>
    {/if}
  </section>

  <!-- Provider Catalog (always visible when 0 configured, or when Add provider is clicked) -->
  {#if catalogOpen || instances.length === 0}
    <section class="flex flex-col gap-4 border-t border-border pt-4" aria-label="Add an AI provider" data-testid="provider-catalog">
      <div>
        <h3 class="text-sm font-semibold">Add a provider</h3>
        <p class="text-xs text-muted">Choose a CLI subscription, bring your own API key, or point at a free local model server.</p>
      </div>
      {#each catalogByGroup as group (group.id)}
        <div class="flex flex-col gap-2">
          <div>
            <h4 class="eyebrow">{group.title}</h4>
            <p class="text-[11.5px] text-faint">{group.note}</p>
          </div>
          <div class="grid gap-2.5 sm:grid-cols-2 lg:grid-cols-3">
            {#each CATALOG.filter((c) => c.group === group.id) as item (item.driver)}
              <button
                type="button"
                class="card flex flex-col items-start gap-1.5 p-3 text-left transition-colors hover:border-accent/60 hover:bg-surface-2 disabled:opacity-50"
                disabled={daemonOffline}
                data-testid="catalog-{item.driver}"
                onclick={() => startAdd(item)}
              >
                <div class="flex w-full items-center gap-2">
                  <Icon name={item.icon} size={15} class="text-accent" />
                  <span class="text-[13px] font-semibold text-fg">{item.name}</span>
                  <Icon name="plus" size={13} class="ms-auto text-muted" />
                </div>
                <p class="text-[11.5px] leading-snug text-muted">{item.summary}</p>
              </button>
            {/each}
          </div>
        </div>
      {/each}
    </section>
  {/if}
</div>
