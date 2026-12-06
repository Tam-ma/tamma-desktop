<!--
  3-step Add Provider wizard (Provider → Setup & Identity → Sign in), modeled on
  T3 Code's AddProviderInstanceDialog. Supports adding multiple instances of the
  same CLI driver, runs real binary/version/auth detection, and launches each
  CLI's own login flow in an interactive terminal. Never asks for API keys.
-->
<script lang="ts">
  import { plainText } from "../../../text-entry";
  import { toTransportError } from "../../../ipc/transport";
  import AccountFolder from "./AccountFolder.svelte";
  import { chosenHome, existingSignIns, firstUnused, sameHome, signInsFor } from "./existingSignIns.svelte";
  import type { AccountHome } from "../../../ipc/daemon-ops";
  import { untrack } from "svelte";
  import { i18n } from "../../../i18n/i18n.svelte";
  import { Dialog } from "bits-ui";
  import { daemon } from "../../../stores/daemon.svelte";
  import Icon from "../../primitives/Icon.svelte";
  import AddProviderInstanceWizardSteps from "./AddProviderInstanceWizardSteps.svelte";
  import ToolNotFound from "./ToolNotFound.svelte";
  import ToolInstallHelp from "../../tools/ToolInstallHelp.svelte";
  import { SYSTEM_TOOL_INSTALLS, type SystemToolId } from "../../../tools/install-links";
  import type { SystemToolDetection } from "../../../ipc/types";
  import { invoke } from "@tauri-apps/api/core";
  import {
    accountFolderErrorMessage,
    getProviderIdentityDraft,
    normalFolderFor,
    normalFolderOwner,
    resolveWizardNavigation,
    updateProviderIdentityDraft,
    type ProviderIdentityDraft,
  } from "./AddProviderInstanceDialog.logic";
  import ProviderAccentColorPicker from "./ProviderAccentColorPicker.svelte";
  import ProviderAuthenticationSection from "./ProviderAuthenticationSection.svelte";
  import {
    ALL_CLI_DRIVERS,
    FEATURED_DRIVERS,
    getDriverMeta,
    MORE_DRIVERS,
    registryDrivers,
    type ProviderDriverMeta,
    type ProviderDriverKind,
  } from "./providerDriverMeta";
  import {
    deriveAvailableInstanceId,
    validateInstanceId,
  } from "./ProvidersSettingsPanel.logic";
  import {
    getProviderVersionLabel,
    normalizeProviderInstance,
    type ProviderDetection,
    type ProviderInstance,
  } from "./providerStatus";
  import {
    probeAllDrivers,
    probeProviderCli,
    providerSettingsStore,
  } from "./providerStore.svelte";

  let {
    open = $bindable(false),
    initialDriver,
    initialHome,
    initialFolderVariable,
    existingIds,
    daemonOffline = false,
    onCreated,
  }: {
    open?: boolean;
    initialDriver?: ProviderDriverKind | undefined;
    /** Folder to start with, e.g. an existing folder Tamma was opened with. */
    initialHome?: AccountHome | undefined;
    /** The folder variable of `initialDriver`, known before the agent list loads. */
    initialFolderVariable?: string | undefined;
    existingIds: ReadonlySet<string>;
    daemonOffline?: boolean;
    onCreated: (instance: ProviderInstance, detection: ProviderDetection | null) => void;
  } = $props();

  let step = $state(0);
  let selectedDriver = $state<ProviderDriverKind>("claudeAgent");
  let agents = $state<ProviderDriverMeta[]>([]);
  let catalogFailed = $state(false);
  async function loadAgents() {
    try {
      agents = registryDrivers(await daemon.request("daemon_call", { op: { op: "provider_acp_agents" } }));
      catalogFailed = agents.length === 0;
    } catch {
      catalogFailed = true;
    }
  }

  let showMore = $state(false);
  let drafts = $state<Record<string, ProviderIdentityDraft>>({});
  let probingAll = $state(false);
  let probingBinary = $state(false);
  let probeResult = $state<ProviderDetection | null>(null);
  let missingPrereq = $state<SystemToolDetection | null>(null);
  let accountHome = $state<AccountHome>("system");
  // Set once the person picks a sign-in themselves; until then the first unused one is chosen.
  let folderPicked = $state(false);
  let creating = $state(false);
  let error = $state<string | null>(null);
  let createdInstance = $state<ProviderInstance | null>(null);

  const selectedMeta = $derived(agents.find((agent) => agent.driverKind === selectedDriver) ?? getDriverMeta(selectedDriver) ?? FEATURED_DRIVERS[0]!);
  const folderVariable = $derived(
    selectedMeta.profileEnvVar
      ?? providerSettingsStore.instances.find(i => i.driver === selectedDriver)?.profileEnvVar
      ?? (selectedDriver === initialDriver ? initialFolderVariable : undefined),
  );
  const isolationUnavailable = $derived(selectedDriver.startsWith("acpRegistry:") && !folderVariable);
  // Only one account per tool can use the tool's normal folder; the backend enforces this too.
  const normalOwner = $derived(normalFolderOwner(providerSettingsStore.instances, selectedDriver, undefined, "subscription"));
  const normalFolder = $derived(normalFolderFor(providerSettingsStore.instances, selectedDriver, providerSettingsStore.normalFolders));
  const onlyAccountTaken = $derived(isolationUnavailable && !!normalOwner);
  const signIns = $derived(signInsFor(existingSignIns.list, selectedDriver, folderVariable));
  /** The chosen sign-in, when another account already uses it (the list can change while open). */
  const takenChoice = $derived(signIns.find((s) => s.usedBy && sameHome(s.home, accountHome)) ?? null);
  const draft = $derived(getProviderIdentityDraft(drafts, selectedDriver, selectedMeta.label));
  const resolvedInstanceId = $derived(
    draft.instanceIdOverride !== null
      ? draft.instanceIdOverride
      : deriveAvailableInstanceId(selectedDriver, draft.label, selectedMeta.label, existingIds),
  );
  const instanceIdError = $derived(
    createdInstance ? null : validateInstanceId(resolvedInstanceId, existingIds),
  );
  const activeDetection = $derived(
    createdInstance
      ? providerSettingsStore.detectionsByInstance[createdInstance.instanceId]
      : probeResult && probeResult.driver === selectedDriver
      ? probeResult
      : providerSettingsStore.detectionsByDriver[selectedDriver],
  );
  const stepSummaries = $derived<[string | null, string | null, string | null]>([
    selectedMeta.label,
    step >= 1 ? draft.label.trim() || resolvedInstanceId : null,
    createdInstance
      ? activeDetection?.authState === "authenticated"
        ? "Signed in"
        : "Optional"
      : null,
  ]);

  function resetFolder(driver: ProviderDriverKind) {
    const folderVariable = getDriverMeta(driver)?.profileEnvVar ?? providerSettingsStore.instances.find(i => i.driver === driver)?.profileEnvVar;
    const alreadyUsed = providerSettingsStore.instances.some(instance => {
      const tool = getDriverMeta(instance.driver);
      return instance.driver === driver || (!!folderVariable && (instance.profileEnvVar ?? tool?.profileEnvVar) === folderVariable);
    });
    accountHome = alreadyUsed && (!driver.startsWith("acpRegistry:") || !!folderVariable) ? "isolated" : "system";
    folderPicked = false;
  }

  // Start with the first sign-in already on this computer that no other account uses.
  $effect(() => {
    const first = firstUnused(signIns);
    if (first && !untrack(() => folderPicked) && !(selectedDriver === initialDriver && initialHome)) {
      accountHome = typeof first.home === "object" ? { custom: first.home.custom } : first.home;
    }
  });

  // A sign-in that became taken while the dialog was open: move to the first free one.
  $effect(() => {
    if (takenChoice) {
      const next = firstUnused(signIns)?.home ?? "isolated";
      accountHome = typeof next === "object" ? { custom: next.custom } : next;
    }
  });

  // Accounts can finish loading after the wizard opens; never leave a taken normal folder selected.
  $effect(() => {
    if (normalOwner && !isolationUnavailable && untrack(() => accountHome) === "system") accountHome = "isolated";
  });

  function resetWizard(): void {
    step = 0;
    selectedDriver = initialDriver ?? "claudeAgent";
    resetFolder(selectedDriver);
    if (initialHome) accountHome = typeof initialHome === "object" ? { custom: initialHome.custom } : initialHome;
    // A tool listed under "Show more" is shown selected.
    showMore = MORE_DRIVERS.some((d) => d.driverKind === selectedDriver);
    drafts = {};
    probeResult = null;
    missingPrereq = null;
    creating = false;
    error = null;
    createdInstance = null;
  }

  async function probeAll(): Promise<void> {
    probingAll = true;
    try {
      const results = await probeAllDrivers(
        ALL_CLI_DRIVERS.map((d) => d.driverKind),
        !daemonOffline,
      );
      for (const det of results) {
        providerSettingsStore.setDriverDetection(det.driver, det);
      }
    } finally {
      probingAll = false;
    }
  }

  async function probeSelected(binaryOverride?: string): Promise<void> {
    probingBinary = true;
    error = null;
    try {
      const det = await probeProviderCli({
        instanceId: createdInstance?.instanceId,
        driver: selectedDriver,
        binary: binaryOverride ?? draft.binaryPath,
        daemonOnline: !daemonOffline,
      });
      if (det) {
        probeResult = det;
        if (!(binaryOverride ?? draft.binaryPath).trim()) {
          providerSettingsStore.setDriverDetection(det.driver, det);
        }
        if (createdInstance) {
          providerSettingsStore.setInstanceDetection(createdInstance.instanceId, det);
        }
      }
    } finally {
      probingBinary = false;
    }
  }

  const requiredPrereq = $derived.by<SystemToolId | null>(() => {
    const hint = (selectedMeta.installHint ?? "").trim().toLowerCase();
    if (hint.startsWith("npm ") || hint.startsWith("npx ")) return "node";
    if (hint.startsWith("uv ") || hint.startsWith("uvx ")) return "uv";
    return null;
  });

  $effect(() => {
    const prereq = requiredPrereq;
    const missingCli = open && step === 1 && !!activeDetection && !activeDetection.installed;
    if (!missingCli || !prereq) {
      missingPrereq = null;
      return;
    }
    let cancelled = false;
    const tools = prereq === "node" ? ["node", "npm"] : [prereq];
    void daemon
      .request("detect_system_tools", { tools })
      .then((results) => {
        if (cancelled || !Array.isArray(results)) return;
        missingPrereq = results.find((r) => !r.installed) ?? null;
      })
      .catch(() => {
        if (!cancelled) missingPrereq = null;
      });
    return () => {
      cancelled = true;
    };
  });

  /** "Choose the file…": the person picks the program; it is checked like a typed path. */
  async function chooseBinaryFile(): Promise<void> {
    error = null;
    try {
      const path = await invoke<string | null>("pick_tool_binary");
      if (!path) return;
      patchDraft({ binaryPath: path });
      await probeSelected(path);
    } catch (e) {
      error = toTransportError(e).message;
    }
  }

  $effect(() => {
    if (open) {
      untrack(resetWizard);
      void existingSignIns.refresh();
      void probeAll();
      void loadAgents();
    }
  });

  function patchDraft(update: Partial<ProviderIdentityDraft>): void {
    drafts = updateProviderIdentityDraft(drafts, selectedDriver, selectedMeta.label, update);
  }

  function navigateTo(targetStep: number): void {
    const res = resolveWizardNavigation(step, targetStep, {
      instanceIdError,
      createdInstanceId: createdInstance?.instanceId ?? null,
    });
    if (res.kind === "blocked") {
      error = res.error;
      step = res.step;
      return;
    }
    error = null;
    if (res.step === 2 && !createdInstance) {
      void createInstance();
      return;
    }
    step = res.step;
    if (res.step === 1) {
      probeResult = providerSettingsStore.detectionsByDriver[selectedDriver] ?? null;
      void probeSelected(draft.binaryPath);
    }
  }

  async function createInstance(): Promise<void> {
    // The step header can start this too; a tool whose only folder is taken can't add another.
    if (onlyAccountTaken || takenChoice) return;
    if (typeof accountHome === "object" && !accountHome.custom.trim()) return;
    if (daemonOffline) {
      error = "Reconnect Tamma before adding a provider.";
      return;
    }
    if (instanceIdError) {
      error = instanceIdError;
      return;
    }
    creating = true;
    error = null;
    const cleanId = resolvedInstanceId.trim();
    const displayName = draft.label.trim() || selectedMeta.label;
    const binary = draft.binaryPath.trim();
    const accentColor = draft.accentColor.trim();
    try {
      const raw = await daemon.request("daemon_call", {
        op: {
          op: "provider_account_register",
          instance_id: cleanId,
          account_home: chosenHome(accountHome, normalFolder?.folder),
          driver: selectedDriver,
          display_name: displayName,
          billing: "subscription",
          enabled: true,
          ...(accentColor ? { accent_color: accentColor } : {}),
          ...(binary ? { binary } : {}),
        },
      });
      const inst =
        normalizeProviderInstance(raw) ?? {
          instanceId: cleanId,
          driver: selectedDriver,
          displayName,
          account: "",
          plan: "",
          enabled: true,
          accentColor: accentColor || null,
          binaryPath: binary || null,
          models: [],
          state: "active",
          generation: 1,
        };
      createdInstance = inst;
      onCreated(inst, null);
      step = 2;
      const det = await probeProviderCli({
        instanceId: inst.instanceId,
        driver: inst.driver,
        binary: inst.binaryPath,
        daemonOnline: true,
      });
      if (det) {
        probeResult = det;
        providerSettingsStore.setInstanceDetection(inst.instanceId, det);
      }

    } catch (e) {
      error = accountFolderErrorMessage(toTransportError(e), selectedMeta.shortLabel, providerSettingsStore.instances);
    } finally {
      creating = false;
    }
  }

  function finish(): void {
    open = false;
  }
</script>

<Dialog.Root bind:open>
  <Dialog.Portal>
    <Dialog.Overlay class="fixed inset-0 z-40 bg-scrim" />
    <Dialog.Content
      class="fixed top-1/2 left-1/2 z-50 flex max-h-[88vh] w-[620px] max-w-[94vw] -translate-x-1/2 -translate-y-1/2 flex-col overflow-hidden dialog-surface"
      data-testid="add-provider-dialog"
    >
      <div class="flex items-start justify-between gap-3 border-b border-line px-5 py-4">
        <div>
          <Dialog.Title class="text-base font-semibold text-fg">Add provider</Dialog.Title>
          <Dialog.Description class="mt-0.5 text-xs text-muted">
            Connect a local CLI subscription. Tamma never stores API keys here — sign in directly through the provider's CLI.
          </Dialog.Description>
        </div>
        <Dialog.Close class="icon-btn !size-7 text-muted" aria-label="Close">
          <Icon name="x" size={14} />
        </Dialog.Close>
      </div>

      <div class="border-b border-line px-5 py-3">
        <AddProviderInstanceWizardSteps
          currentStep={step}
          summaries={stepSummaries}
          createdInstanceId={createdInstance?.instanceId ?? null}
          onStepClick={(idx) => navigateTo(idx)}
        />
      </div>

      <div class="flex-1 overflow-y-auto px-5 py-4">
        {#if error}
          <div class="mb-3 flex items-center gap-2 rounded-lg border border-danger/40 bg-danger/10 px-3 py-2 text-xs text-danger" role="alert">
            <Icon name="alert" size={14} class="shrink-0" />
            <span>{error}</span>
          </div>
        {/if}

        {#if step === 0}
          <div class="flex flex-col gap-3" data-testid="wizard-panel-provider">
            <div class="grid gap-2.5 sm:grid-cols-2" role="radiogroup" aria-label="Choose a CLI provider">
              {#each FEATURED_DRIVERS as item (item.driverKind)}
                {@const det = providerSettingsStore.detectionsByDriver[item.driverKind]}
                {@const ver = getProviderVersionLabel(det?.version)}
                {@const isSelected = selectedDriver === item.driverKind}
                <button
                  type="button"
                  role="radio"
                  aria-checked={isSelected}
                  data-testid="wizard-driver-{item.driverKind}"
                  class="flex flex-col items-start gap-1.5 rounded-lg border p-3 text-left transition-colors {isSelected
                    ? 'border-accent bg-surface-2 ring-1 ring-accent/40'
                    : 'border-line bg-bg/40 hover:border-border hover:bg-hover'}"
                  onclick={() => {
                    selectedDriver = item.driverKind;
                    resetFolder(item.driverKind);
                    error = null;
                  }}
                >
                  <div class="flex w-full items-center gap-2">
                    <span
                      class="flex size-6 shrink-0 items-center justify-center rounded text-2xs font-semibold"
                      style="background-color: {item.defaultAccent}22; color: {item.defaultAccent};"
                    >
                      {item.shortLabel.slice(0, 2).toUpperCase()}
                    </span>
                    <span class="text-xs font-semibold text-fg">{item.label}</span>
                    <span class="ms-auto flex items-center gap-1 text-2xs">
                      {#if det?.installed}
                        <span class="inline-block size-1.5 rounded-full bg-ok"></span>
                        <span class="font-mono text-ok">{ver ?? "Installed"}</span>
                      {:else if det}
                        <span class="inline-block size-1.5 rounded-full bg-faint"></span>
                        <span class="text-faint">Not found</span>
                      {:else if probingAll}
                        <span class="text-faint">Checking…</span>
                      {/if}
                    </span>
                  </div>
                  <p class="text-xs leading-snug text-muted">{item.summary}</p>
                </button>
              {/each}
            </div>

            {#if MORE_DRIVERS.length > 0}
              <div>
                <button
                  type="button"
                  class="btn btn-sm btn-ghost text-xs text-muted"
                  data-testid="wizard-show-more"
                  onclick={() => (showMore = !showMore)}
                >
                  <Icon name={showMore ? "chevronDown" : "chevronRight"} size={12} />
                  {showMore ? "Hide additional providers" : `Show more (${MORE_DRIVERS.length})`}
                </button>
                {#if showMore}
                  <div class="mt-2 grid gap-2.5 sm:grid-cols-2" role="radiogroup" aria-label="Additional CLI providers">
                    {#each MORE_DRIVERS as item (item.driverKind)}
                      {@const det = providerSettingsStore.detectionsByDriver[item.driverKind]}
                      {@const ver = getProviderVersionLabel(det?.version)}
                      {@const isSelected = selectedDriver === item.driverKind}
                      <button
                        type="button"
                        role="radio"
                        aria-checked={isSelected}
                        data-testid="wizard-driver-{item.driverKind}"
                        class="flex flex-col items-start gap-1.5 rounded-lg border p-3 text-left transition-colors {isSelected
                          ? 'border-accent bg-surface-2 ring-1 ring-accent/40'
                          : 'border-line bg-bg/40 hover:border-border hover:bg-hover'}"
                        onclick={() => {
                          selectedDriver = item.driverKind;
                    resetFolder(item.driverKind);
                          error = null;
                        }}
                      >
                        <div class="flex w-full items-center gap-2">
                          <span
                            class="flex size-6 shrink-0 items-center justify-center rounded text-2xs font-semibold"
                            style="background-color: {item.defaultAccent}22; color: {item.defaultAccent};"
                          >
                            {item.shortLabel.slice(0, 2).toUpperCase()}
                          </span>
                          <span class="text-xs font-semibold text-fg">{item.label}</span>
                          <span class="ms-auto flex items-center gap-1 text-2xs">
                            {#if det?.installed}
                              <span class="inline-block size-1.5 rounded-full bg-ok"></span>
                              <span class="font-mono text-ok">{ver ?? "Installed"}</span>
                            {:else if det}
                              <span class="text-faint">Not found</span>
                            {/if}
                          </span>
                        </div>
                        <p class="text-xs leading-snug text-muted">{item.summary}</p>
                      </button>
                    {/each}
                  </div>
                {/if}
              </div>
            {/if}

            <label class="flex flex-col gap-1 text-xs font-medium">
              {i18n.t("providers.acpAgents")}
              <select data-testid="add-provider-registry-select" class="field" value={selectedDriver.startsWith("acpRegistry:") ? selectedDriver : ""}
                onchange={(event) => { selectedDriver = event.currentTarget.value as ProviderDriverKind; resetFolder(selectedDriver); }}>
                <option value="" disabled>{i18n.t("providers.chooseAgent")}</option>
                {#each agents as agent (agent.driverKind)}
                  <option value={agent.driverKind} disabled={!agent.available}>{agent.label}</option>
                {/each}
              </select>
            </label>
            {#if catalogFailed}<p class="text-xs text-muted">{i18n.t("providers.registryUnavailable")}</p>{/if}
          </div>
        {:else if step === 1}
          <div class="flex flex-col gap-4" data-testid="wizard-panel-setup">
            <!-- Binary detection -->
            <div class="flex flex-col gap-2 rounded-lg border border-line bg-surface-2 p-3">
              <div class="flex items-center justify-between gap-2">
                <div class="flex items-center gap-2 text-xs">
                  <span
                    class="inline-block size-2 rounded-full {activeDetection?.installed ? 'bg-ok' : activeDetection ? 'bg-danger' : 'bg-muted'}"
                  ></span>
                  <span class="font-medium text-fg">
                    {#if probingBinary}
                      Checking {selectedMeta.defaultBinary}…
                    {:else if activeDetection?.installed}
                      {selectedMeta.label} detected{activeDetection.version ? ` (v${activeDetection.version})` : ""}
                    {:else if activeDetection?.appInstalled}
                      {i18n.t("provider.tool.cliMissing", { tool: activeDetection.binaryName })}
                    {:else if activeDetection}
                      {i18n.t("provider.tool.notFoundNamed", { tool: activeDetection.binaryName })}
                    {:else}
                      {selectedMeta.label} CLI
                    {/if}
                  </span>
                </div>
                <button
                  type="button"
                  class="btn btn-sm btn-ghost !h-6 text-2xs"
                  disabled={probingBinary}
                  data-testid="wizard-detect-btn"
                  onclick={() => void probeSelected(draft.binaryPath)}
                >
                  <Icon name="refresh" size={11} />Detect
                </button>
              </div>
              {#if activeDetection?.binaryPath}
                <p class="truncate font-mono text-2xs text-muted">{activeDetection.binaryPath}</p>
                {#if activeDetection.otherAppCopy}
                  <p class="text-xs text-warn" data-testid="wizard-other-app-copy">{i18n.t("provider.tool.otherAppCopy")}</p>
                {/if}
              {:else if activeDetection && !activeDetection.installed}
                <ToolNotFound
                  detection={activeDetection}
                  toolLabel={selectedMeta.shortLabel}
                  disabled={daemonOffline || probingBinary}
                  onChooseFile={() => void chooseBinaryFile()}
                />
                <p class="text-xs text-muted">
                  {#if selectedMeta.installHint}
                    {i18n.t("providers.installAgent")}<code class="mt-1 block break-all select-all">{selectedMeta.installHint}</code>
                  {:else}
                  Install <code class="font-mono text-fg">{selectedMeta.defaultBinary}</code> or enter its full path below. You can still finish adding this instance now.
                  {/if}
                </p>
                {#if missingPrereq && Object.hasOwn(SYSTEM_TOOL_INSTALLS, missingPrereq.id)}
                  {@const prereqId = missingPrereq.id as SystemToolId}
                  <p class="text-xs text-warn" data-testid="wizard-missing-prereq">
                    {i18n.t("tool.install.nodeNeededForHint", { tool: SYSTEM_TOOL_INSTALLS[prereqId].label })}
                  </p>
                  <ToolInstallHelp tool={prereqId} searched={missingPrereq.searched} compact />
                {/if}
              {/if}

              <label class="mt-1 flex flex-col gap-1 text-xs">
                <span class="text-2xs font-medium text-muted">CLI binary path (optional override)</span>
                <input {...plainText}
                  type="text"
                  class="field !h-8 font-mono text-xs"
                  placeholder={activeDetection?.binaryPath ?? selectedMeta.defaultBinary}
                  value={draft.binaryPath}
                  data-testid="wizard-binary-input"
                  oninput={(e) => patchDraft({ binaryPath: e.currentTarget.value })}
                />
              </label>
            </div>

            {#if onlyAccountTaken && normalOwner}
              <p class="text-xs text-muted" data-testid="normal-folder-in-use">
                {i18n.t("provider.systemOnlyInUse", { tool: selectedMeta.shortLabel, name: normalOwner.displayName })}
              </p>
            {:else if isolationUnavailable}
              <p class="text-xs text-muted">{i18n.t("providers.unknownAccountFolder")}</p>
            {:else}
              <AccountFolder bind:home={accountHome} custom={!!folderVariable} toolName={selectedMeta.shortLabel} {normalFolder} normalInUse={normalOwner}
                {signIns} onPick={() => (folderPicked = true)} />
            {/if}

            <!-- Identity -->
            <div class="flex flex-wrap items-end gap-3">
              <div class="flex flex-col gap-1">
                <span class="text-2xs font-medium text-muted">Accent</span>
                <ProviderAccentColorPicker
                  displayName={draft.label || selectedMeta.label}
                  value={draft.accentColor}
                  onCommit={(color) => patchDraft({ accentColor: color })}
                />
              </div>

              <label class="flex min-w-48 flex-1 flex-col gap-1 text-xs">
                <span class="text-2xs font-medium text-muted">Display name</span>
                <input {...plainText}
                  type="text"
                  class="field !h-8 text-xs"
                  placeholder={selectedMeta.label}
                  value={draft.label}
                  data-testid="wizard-display-name"
                  oninput={(e) => patchDraft({ label: e.currentTarget.value })}
                />
              </label>
            </div>

            <label class="flex flex-col gap-1 text-xs">
              <span class="text-2xs font-medium text-muted">Instance ID</span>
              <input {...plainText}
                type="text"
                class="field !h-8 font-mono text-xs"
                value={resolvedInstanceId}
                data-testid="wizard-instance-id"
                oninput={(e) => patchDraft({ instanceIdOverride: e.currentTarget.value })}
              />
              {#if instanceIdError}
                <span class="text-2xs text-danger">{instanceIdError}</span>
              {:else}
                <span class="text-2xs text-faint">
                  Identifies this account in Tamma.
                </span>
              {/if}
            </label>
          </div>
        {:else if createdInstance}
          <div class="flex flex-col gap-3" data-testid="wizard-panel-signin">
            <div class="rounded-lg border border-ok/30 bg-ok/10 px-3 py-2 text-xs text-ok">
              Added <strong>{createdInstance.displayName}</strong> (<code class="font-mono">{createdInstance.instanceId}</code>).
            </div>

            <ProviderAuthenticationSection
              instance={createdInstance}
              detection={activeDetection}
              {daemonOffline}
              autoOpenTerminal={true}
              onRefreshDetection={() => probeSelected(createdInstance?.binaryPath ?? undefined)}
            />
          </div>
        {/if}
      </div>

      <div class="flex items-center justify-between gap-2 border-t border-line px-5 py-3">
        {#if step === 0}
          <button data-testid="add-provider-close" type="button" class="btn btn-sm btn-ghost" onclick={() => (open = false)}>Cancel</button>
          <button
            type="button"
            class="btn btn-sm btn-primary"
            data-testid="wizard-next-btn"
            onclick={() => navigateTo(1)}
          >
            Continue
          </button>
        {:else if step === 1}
          <button data-testid="add-provider-start-over" type="button" class="btn btn-sm btn-ghost" onclick={() => navigateTo(0)}>Back</button>
          <button
            type="button"
            class="btn btn-sm btn-primary"
            disabled={creating || daemonOffline || instanceIdError !== null || onlyAccountTaken || !!takenChoice || (typeof accountHome === "object" && !accountHome.custom.trim())}
            data-testid="wizard-create-btn"
            onclick={() => void createInstance()}
          >
            {creating ? "Adding…" : "Add & sign in"}
          </button>
        {:else}
          <span class="text-2xs text-faint">You can also sign in or switch accounts later from Settings → Providers.</span>
          <button
            type="button"
            class="btn btn-sm btn-primary"
            data-testid="wizard-done-btn"
            onclick={finish}
          >
            {activeDetection?.authState === "authenticated" ? "Done" : "Finish"}
          </button>
        {/if}
      </div>
    </Dialog.Content>
  </Dialog.Portal>
</Dialog.Root>
