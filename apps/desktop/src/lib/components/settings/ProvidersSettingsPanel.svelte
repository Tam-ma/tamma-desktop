<!--
  Settings → Providers panel modeled on T3 Code's ProviderSettingsPanel.

  Product rules:
  - Tamma Desktop runs agents locally through the user's own CLI subscriptions
    (Claude Code, Codex, Gemini CLI, Cursor Agent, OpenCode, and similar).
  - Sign-in is each tool's own. An agent that needs an API key gets it from the account's
    Environment section: the key is kept in the system keychain, never in a file, and never
    shown again.
  - Works 100% locally with no Tamma AI account required.
  - Reports real CLI install/version/auth detection from PATH / tammad / Tauri
    — never fabricates fake or demo provider entries.
-->
<script lang="ts">
  import { arr, obj } from "../../ipc/daemon-ops";
  import { selectTransport } from "../../ipc/select";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import { ROLES_PAGE } from "../../settings/rolesPrompt.svelte";
  import Icon from "../primitives/Icon.svelte";
  import AddProviderInstanceDialog from "./providers/AddProviderInstanceDialog.svelte";
  import ProviderInstanceCard from "./providers/ProviderInstanceCard.svelte";
  import { existingSignIns } from "./providers/existingSignIns.svelte";
  import { t } from "../../i18n/i18n.svelte";
  import { refreshTools, TOOLS_REFRESHED_EVENT } from "./providers/toolRefresh";
  import type { AccountHome } from "../../ipc/daemon-ops";
  import { getDriverMeta, type ProviderDriverKind, FEATURED_DRIVERS } from "./providers/providerDriverMeta";
  import {
    resolveSelectedInstanceId,
    sortProviderInstances,
  } from "./providers/ProvidersSettingsPanel.logic";
  import {
    formatRelativeChecked,
    getProviderVersionLabel,
    normalizeProviderInstance,
    type ProviderDetection,
    type ProviderInstance,
  } from "./providers/providerStatus";
  import {
    probeAllDrivers,
    probeProviderCli,
    parseNormalFolders,
    providerSettingsStore,
    type InstanceModelPrefs,
  } from "./providers/providerStore.svelte";
  import {
    loadInheritedFolders,
    markInheritedFolderSeen,
    type InheritedFolder,
  } from "./providers/inheritedFolders";
  import { TOOL_FOLDER_DRIVERS } from "./providers/AddProviderInstanceDialog.logic";

  let loading = $state(false);
  let loadError = $state<string | null>(null);
  let reconnecting = $state(false);
  let initialDriver = $state<ProviderDriverKind>();
  let initialHome = $state<AccountHome>();
  let initialFolderVariable = $state<string>();
  let inherited = $state<InheritedFolder[]>([]);
  // The notice whose folder the wizard is adding; it goes away only once the account exists.
  let addingInherited = $state<InheritedFolder | null>(null);

  $effect(() => {
    void loadInheritedFolders().then((found) => (inherited = found));
  });

  function closeInherited(folder: InheritedFolder) {
    markInheritedFolderSeen(folder);
    inherited = inherited.filter((f) => f !== folder);
  }

  function addInherited(folder: InheritedFolder) {
    const tool = TOOL_FOLDER_DRIVERS[folder.variable];
    openWizard(tool?.driver as ProviderDriverKind | undefined, { custom: folder.folder }, folder.variable);
    addingInherited = folder;
  }

  $effect(() => {
    if (!addOpen) addingInherited = null;
  });
  let addOpen = $state(false);
  let selectedId = $state<string | null>(null);
  let refreshingModelsFor = $state<string | null>(null);
  let lastCheckedAtMs = $state<number | null>(null);
  let nowTick = $state(Date.now());

  const daemonOffline = $derived(
    daemon.connection.source === "tammad" && daemon.state.live?.state === "disconnected",
  );
  const sortedInstances = $derived(sortProviderInstances(providerSettingsStore.instances));
  const activeSelectedId = $derived(resolveSelectedInstanceId(sortedInstances, selectedId));
  const selectedInstance = $derived(
    sortedInstances.find((inst) => inst.instanceId === activeSelectedId) ?? null,
  );
  const selectedTool = $derived(selectedInstance ? getDriverMeta(selectedInstance.driver) : undefined);
  const existingIds = $derived(new Set(providerSettingsStore.instances.map((i) => i.instanceId)));
  const checkedLabel = $derived(formatRelativeChecked(lastCheckedAtMs, nowTick));
  const detectedOnMachine = $derived(
    FEATURED_DRIVERS.map((meta) => ({
      meta,
      detection: providerSettingsStore.detectionsByDriver[meta.driverKind],
    })).filter((entry) => entry.detection?.installed),
  );

  $effect(() => {
    const id = setInterval(() => {
      nowTick = Date.now();
    }, 30_000);
    return () => clearInterval(id);
  });

  async function detectForInstance(inst: ProviderInstance): Promise<void> {
    const det = await probeProviderCli({
      instanceId: inst.instanceId,
      driver: inst.driver,
      binary: inst.binaryPath,
      daemonOnline: !daemonOffline,
    });
    if (det) {
      providerSettingsStore.setInstanceDetection(inst.instanceId, det);
      lastCheckedAtMs = Math.max(lastCheckedAtMs ?? 0, det.checkedAtMs);
    }
  }

  async function detectFeaturedDrivers(): Promise<void> {
    const results = await probeAllDrivers(
      FEATURED_DRIVERS.map((d) => d.driverKind),
      !daemonOffline,
    );
    for (const det of results) {
      providerSettingsStore.setDriverDetection(det.driver, det);
      lastCheckedAtMs = Math.max(lastCheckedAtMs ?? 0, det.checkedAtMs);
    }
  }

  async function refreshAll(): Promise<void> {
    loading = true;
    loadError = null;
    try {
      if (!daemonOffline) {
        const raw = await daemon.request("daemon_call", {
          op: { op: "provider_account_list", include_removed: false },
        });
        const list = Array.isArray(raw)
          ? raw
          : arr(obj(raw)["accounts"]).length
            ? arr(obj(raw)["accounts"])
            : arr(obj(raw)["instances"]);
        const normalized = list
          .map(normalizeProviderInstance)
          .filter((x): x is ProviderInstance => x !== null);
        providerSettingsStore.replaceInstancesFromDaemon(normalized);
        providerSettingsStore.normalFolders = parseNormalFolders(obj(raw)["normal_folders"]);
        // Sign-ins already on this computer, for the Sign-in choice (kept in memory only).
        void existingSignIns.refresh();
        for (const instance of normalized) {
          const legacy = providerSettingsStore.prefsFor(instance.instanceId).customModels;
          if (instance.customModels && legacy.length) {
            const missing = legacy.filter(model => !instance.models.includes(model));
            if (missing.length) await updateInstance(instance, {models: [...instance.models, ...missing]});
            providerSettingsStore.updateModelPrefs(instance.instanceId, {customModels: []});
          }
        }
      }

      const current = providerSettingsStore.instances;
      if (current.length > 0) {
        await Promise.all(current.map((inst) => detectForInstance(inst)));
      } else {
        await detectFeaturedDrivers();
      }
      if (lastCheckedAtMs === null) {
        lastCheckedAtMs = Date.now();
      }
    } catch (e) {
      loadError = e instanceof Error ? e.message : String(e);
    } finally {
      loading = false;
    }
  }

  /** "Check again": read the tool PATH now (a tool installed or moved since), then check each. */
  async function checkAgain(): Promise<void> {
    await refreshTools(true);
    await refreshAll();
  }

  // The window came back to the front (at most once a minute): check each tool again.
  $effect(() => {
    const onRefreshed = () => void refreshAll();
    window.addEventListener(TOOLS_REFRESHED_EVENT, onRefreshed);
    return () => window.removeEventListener(TOOLS_REFRESHED_EVENT, onRefreshed);
  });

  const catalogEvent = $derived(daemon.state.dcb.slice().reverse().find(e => e.type === "PROVIDER.ACCOUNT.MODELS_REFRESHED")?.event_id);
  $effect(() => {
    void catalogEvent;
    void daemon.connection.phase;
    void daemon.state.live?.state;
    if (daemon.connection.phase === "connected" || daemonOffline) {
      void refreshAll();
    }
  });

  async function updateInstance(
    inst: ProviderInstance,
    patch: {
      account_home?: AccountHome;
      display_name?: string;
      enabled?: boolean;
      accent_color?: string;
      binary?: string;
      models?: string[];
      default_model?: string;
    },
  ): Promise<void> {
    const raw = await daemon.request("daemon_call", {
      op: {
        op: "provider_account_update",
        instance_id: inst.instanceId,
        ...(inst.generation !== null ? { expected_generation: inst.generation } : {}),
        ...patch,
      },
    });
    const updated = normalizeProviderInstance(raw);
    if (updated) {
      providerSettingsStore.upsertInstance(updated);
      if (patch.account_home !== undefined) void existingSignIns.refresh();
      if (patch.binary !== undefined || patch.account_home !== undefined) {
        await detectForInstance(updated);
      }
    } else {
      await refreshAll();
    }
  }

  async function removeInstance(inst: ProviderInstance): Promise<void> {
    await daemon.request("daemon_call", {
      op: {
        op: "provider_account_remove",
        instance_id: inst.instanceId,
        ...(inst.generation !== null ? { expected_generation: inst.generation } : {}),
      },
    });
    providerSettingsStore.removeInstanceLocal(inst.instanceId);
    void existingSignIns.refresh();
    if (selectedId === inst.instanceId) {
      selectedId = null;
    }
  }

  async function refreshModels(inst: ProviderInstance): Promise<void> {
    refreshingModelsFor = inst.instanceId;
    loadError = null;
    try {
      const raw = await daemon.request("daemon_call", {
        op: { op: "provider_models_refresh", instance_id: inst.instanceId },
      });
      const models = arr(obj(raw)["models"]).filter(
        (m): m is string => typeof m === "string" && m.trim().length > 0,
      );
      if (models.length > 0) {
        providerSettingsStore.upsertInstance({ ...inst, models });
      }
      await refreshAll();
    } catch (e) {
      loadError = e instanceof Error ? e.message : String(e);
    } finally {
      refreshingModelsFor = null;
    }
  }

  function openWizard(driver?: ProviderDriverKind, home?: AccountHome, folderVariable?: string) {
    initialDriver = driver;
    initialHome = home;
    initialFolderVariable = folderVariable;
    addOpen = true;
  }

  function handleCreated(instance: ProviderInstance, detection: ProviderDetection | null): void {
    if (addingInherited) closeInherited(addingInherited);
    // Discovery may already have published a newer snapshot before the register reply arrived.
    if (!providerSettingsStore.instances.some(i => i.instanceId === instance.instanceId)) {
      providerSettingsStore.upsertInstance(instance);
    }
    if (detection) {
      providerSettingsStore.setInstanceDetection(instance.instanceId, detection);
      lastCheckedAtMs = Math.max(lastCheckedAtMs ?? 0, detection.checkedAtMs);
    }
    selectedId = instance.instanceId;
    // The new account now uses its sign-in: the next "Add" must not offer it as free.
    void existingSignIns.refresh();
  }

  async function handleModelPrefsChange(instanceId: string, patch: Partial<InstanceModelPrefs>): Promise<void> {
    if (patch.customModels) {
      const instance = providerSettingsStore.instances.find(i => i.instanceId === instanceId);
      if (!instance) return;
      const previous = instance.customModels ?? providerSettingsStore.prefsFor(instanceId).customModels;
      const models = [...new Set([...instance.models.filter(m => !previous.includes(m)), ...patch.customModels])];
      try {
        await updateInstance(instance, { models });
        if (instance.customModels) return;
      } catch (e) {
        loadError = e instanceof Error ? e.message : String(e);
        return;
      }
    }
    providerSettingsStore.updateModelPrefs(instanceId, patch);
  }

  async function reconnectDaemon(): Promise<void> {
    reconnecting = true;
    try {
      await daemon.reconnect(selectTransport());
      await refreshAll();
    } finally {
      reconnecting = false;
    }
  }
</script>

<div class="mx-auto flex max-w-5xl flex-col gap-5 p-5" data-testid="providers-settings">
  <!-- Header -->
  <div class="flex flex-wrap items-start justify-between gap-3">
    <div class="min-w-0 flex-1">
      <h2 class="text-base font-semibold text-fg">Providers</h2>
      <p class="mt-0.5 max-w-2xl text-xs text-muted">
        Tamma runs agents locally through your own CLI subscriptions (Claude Code, Codex, Gemini CLI, Cursor Agent, OpenCode). No Tamma account is needed — sign in directly through each provider's CLI.
      </p>
    </div>

    <div class="flex flex-wrap items-center gap-2">
      {#if checkedLabel}
        <span class="text-2xs text-faint" data-testid="providers-checked-at">{checkedLabel}</span>
      {/if}
      <!-- Which account does which work lives in Agents → Roles; the accounts themselves stay here. -->
      <button
        type="button"
        class="btn btn-sm btn-ghost"
        title={t("roles.openFromProvidersHint")}
        data-testid="providers-open-roles"
        onclick={() => ui.showSettings("agents", ROLES_PAGE)}
      >
        {t("roles.openFromProviders")}<Icon name="arrowRight" size={13} class="rtl:-scale-x-100" />
      </button>
      <button
        type="button"
        class="btn btn-sm"
        disabled={loading}
        data-testid="providers-refresh-btn"
        onclick={() => void checkAgain()}
      >
        <Icon name="refresh" size={13} />{loading ? "Checking…" : t("provider.tool.checkAgain")}
      </button>
      <button
        type="button"
        class="btn btn-sm btn-primary"
        disabled={daemonOffline}
        data-testid="add-provider-btn"
        onclick={() => openWizard()}
      >
        <Icon name="plus" size={13} />Add provider
      </button>
    </div>
  </div>

  {#if daemonOffline}
    <div
      class="card flex flex-wrap items-center gap-3 border-warn/40 bg-warn/10 p-4 text-xs"
      role="alert"
      data-testid="providers-daemon-offline"
    >
      <Icon name="alert" size={16} class="shrink-0 text-warn" />
      <div class="min-w-0 flex-1">
        <p class="font-semibold text-fg">Tamma isn't running</p>
        <p class="text-muted">
          Reconnect to add, edit, or sign in to providers.
        </p>
      </div>
      <button data-testid="providers-reconnect"
        type="button"
        class="btn btn-sm btn-primary"
        disabled={reconnecting}
        onclick={() => void reconnectDaemon()}
      >
        <Icon name="refresh" size={13} />{reconnecting ? "Connecting…" : "Start & reconnect"}
      </button>
    </div>
  {/if}

  {#if loadError}
    <div
      class="flex items-center gap-2 rounded-lg border border-danger/40 bg-danger/10 px-3 py-2 text-xs text-danger"
      role="alert"
      data-testid="providers-error"
    >
      <Icon name="alert" size={14} class="shrink-0" />
      <span class="flex-1">{loadError}</span>
      <button data-testid="providers-dismiss-error" type="button" class="icon-btn !size-6" aria-label="Dismiss error" onclick={() => (loadError = null)}>
        <Icon name="x" size={12} />
      </button>
    </div>
  {/if}

  {#each inherited as folder (folder.variable)}
    <div class="card flex flex-wrap items-center gap-3 border-warn/40 bg-warn/10 p-4 text-xs" data-testid="inherited-folder-notice">
      <Icon name="alert" size={16} class="shrink-0 text-warn" />
      <p class="min-w-0 flex-1 text-fg">
        {folder.defaultFolder
          ? t("provider.inheritedNotice", { variable: folder.variable, folder: folder.folder, defaultFolder: folder.defaultFolder })
          : t("provider.inheritedNoticeNoDefault", { variable: folder.variable, folder: folder.folder, tool: TOOL_FOLDER_DRIVERS[folder.variable]?.name ?? folder.variable })}
      </p>
      <button data-testid="providers-inherited-add" type="button" class="btn btn-sm btn-primary" disabled={daemonOffline} onclick={() => addInherited(folder)}>
        {t("provider.inheritedAdd", { folder: folder.folder })}
      </button>
      <button data-testid="providers-inherited-dismiss" type="button" class="btn btn-sm btn-ghost" onclick={() => closeInherited(folder)}>{t("provider.inheritedDismiss")}</button>
    </div>
  {/each}

  {#if sortedInstances.length === 0}
    <section
      class="card flex flex-col items-center gap-3 border-dashed px-6 py-8 text-center"
      data-testid="providers-empty"
    >
      <span class="flex size-10 items-center justify-center rounded-xl bg-surface-2 text-accent">
        <Icon name="cpu" size={20} />
      </span>
      <div class="max-w-md space-y-1">
        <h3 class="text-sm font-semibold text-fg">No providers configured yet</h3>
        <p class="text-xs text-muted">
          Add a local CLI provider like Claude Code, Codex, Gemini CLI, Cursor Agent, or OpenCode to start running tasks with your own subscription.
        </p>
      </div>
      <button
        type="button"
        class="btn btn-sm btn-primary mt-1"
        disabled={daemonOffline}
        data-testid="empty-add-provider-btn"
        onclick={() => openWizard()}
      >
        <Icon name="plus" size={13} />Add provider
      </button>

      {#if detectedOnMachine.length > 0}
        <div
          class="mt-4 w-full max-w-lg rounded-lg border border-line bg-surface-2/60 p-3 text-left"
          data-testid="detected-clis-summary"
        >
          <p class="text-2xs font-medium text-faint">Detected on this machine</p>
          <div class="mt-2 flex flex-wrap gap-2">
            {#each detectedOnMachine as entry (entry.meta.driverKind)}
              {@const ver = getProviderVersionLabel(entry.detection?.version)}
              <span class="chip bg-surface text-xs text-fg">
                <span class="inline-block size-1.5 rounded-full bg-ok"></span>
                <span>{entry.meta.label}</span>
                {#if ver}
                  <span class="font-mono text-2xs text-muted">{ver}</span>
                {/if}
              </span>
            {/each}
          </div>
        </div>
      {/if}
    </section>
  {:else}
    <div class="grid items-start gap-4 lg:grid-cols-[260px_minmax(0,1fr)]" data-testid="providers-master-detail">
      <!-- Master list -->
      <aside class="flex flex-col gap-2" aria-label="Configured providers">
        {#each sortedInstances as inst (inst.instanceId)}
          <ProviderInstanceCard
            mode="list"
            instance={inst}
            detection={providerSettingsStore.detectionsByInstance[inst.instanceId]}
            selected={inst.instanceId === activeSelectedId}
            {daemonOffline}
            modelPrefs={providerSettingsStore.prefsFor(inst.instanceId)}
            onSelect={() => (selectedId = inst.instanceId)}
            onToggleEnabled={(enabled) => updateInstance(inst, { enabled })}
            onUpdateDisplayName={(display_name) => updateInstance(inst, { display_name })}
            onUpdateAccentColor={(accent_color) => updateInstance(inst, { accent_color })}
            onUpdateBinaryPath={(binary) => updateInstance(inst, { binary })}
            onRefreshDetection={() => detectForInstance(inst)}
            onRefreshModels={() => refreshModels(inst)}
            onModelPrefsChange={(patch) => handleModelPrefsChange(inst.instanceId, patch)}
            onRemove={() => removeInstance(inst)}
          />
        {/each}

        <button
          type="button"
          class="btn btn-sm btn-ghost mt-1 justify-start border border-dashed border-line text-xs text-muted hover:border-border hover:text-fg"
          disabled={daemonOffline}
          data-testid="list-add-provider-btn"
          onclick={() => openWizard(selectedTool?.driverKind)}
        >
          <Icon name="plus" size={12} />{selectedTool ? t("provider.another", {tool: selectedTool.label}) : "Add another provider"}
        </button>
      </aside>

      <!-- Detail editor -->
      {#if selectedInstance}
        {#key selectedInstance.instanceId}
        <ProviderInstanceCard
          mode="editor"
          instance={selectedInstance}
          detection={providerSettingsStore.detectionsByInstance[selectedInstance.instanceId]}
          {daemonOffline}
          modelPrefs={providerSettingsStore.prefsFor(selectedInstance.instanceId)}
          refreshingModels={refreshingModelsFor === selectedInstance.instanceId}
          onToggleEnabled={(enabled) => updateInstance(selectedInstance, { enabled })}
          onUpdateModel={(default_model) => updateInstance(selectedInstance, {default_model})}
          onUpdateDisplayName={(display_name) => updateInstance(selectedInstance, { display_name })}
          onUpdateAccentColor={(accent_color) => updateInstance(selectedInstance, { accent_color })}
          onUpdateFolder={(home) => updateInstance(selectedInstance, { account_home: home })}
          onUpdateBinaryPath={(binary) => updateInstance(selectedInstance, { binary })}
          onRefreshDetection={() => detectForInstance(selectedInstance)}
          onRefreshModels={() => refreshModels(selectedInstance)}
          onModelPrefsChange={(patch) => handleModelPrefsChange(selectedInstance.instanceId, patch)}
          onRemove={() => removeInstance(selectedInstance)}
          onSignedOut={() => refreshAll()}
        />
        {/key}
      {/if}
    </div>
  {/if}

  <AddProviderInstanceDialog
    bind:open={addOpen}
    {initialDriver}
    {initialHome}
    {initialFolderVariable}
    {existingIds}
    {daemonOffline}
    onCreated={handleCreated}
  />
</div>
