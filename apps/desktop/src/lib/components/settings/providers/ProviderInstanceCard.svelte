<!--
  Provider instance card supporting master-list row (`mode="list"`) and detail
  editor (`mode="editor"`), modeled on T3 Code's ProviderInstanceCard.
  Sign-in uses each tool's own login; the Environment section can give the account's agent its
  own variables (API keys are kept in the system keychain and never shown again).
-->
<script lang="ts">
  import AccountSecrets from "./AccountSecrets.svelte";
  import { plainText } from "../../../text-entry";
  import { invoke } from "@tauri-apps/api/core";
  import { toTransportError } from "../../../ipc/transport";
  import AccountFolder from "./AccountFolder.svelte";
  import { chosenHome, existingSignIns, sameHome, signInsFor } from "./existingSignIns.svelte";
  import { arr, obj, type AccountHome } from "../../../ipc/daemon-ops";
  import { daemon } from "../../../stores/daemon.svelte";
  import { t, i18n } from "../../../i18n/i18n.svelte";
  import AccountLimits from "../../usage/AccountLimits.svelte";
  import Icon from "../../primitives/Icon.svelte";
  import ProviderAccentColorPicker from "./ProviderAccentColorPicker.svelte";
  import ProviderAuthenticationSection from "./ProviderAuthenticationSection.svelte";
  import ProviderEnvironmentSection from "./ProviderEnvironmentSection.svelte";
  import ProviderModelsSection from "./ProviderModelsSection.svelte";
  import ToolNotFound from "./ToolNotFound.svelte";
  import { getDriverMeta } from "./providerDriverMeta";
  import {
    getProviderStatusKey,
    getProviderSummary,
    getProviderVersionLabel,
    normalizeProviderInstance,
    PROVIDER_STATUS_DOT_CLASS,
    type ProviderDetection,
    type ProviderInstance,
  } from "./providerStatus";
  import { providerSettingsStore, type InstanceModelPrefs } from "./providerStore.svelte";
  import { accountFolderErrorMessage, normalFolderFor, normalFolderOwner } from "./AddProviderInstanceDialog.logic";

  type BaseProps = {
    instance: ProviderInstance;
    detection: ProviderDetection | undefined;
    selected?: boolean;
    daemonOffline?: boolean;
    refreshingModels?: boolean;
    onSelect?: (() => void) | undefined;
    onToggleEnabled: (enabled: boolean) => Promise<void>;
    onUpdateModel?: ((model: string) => Promise<void>) | undefined;
    onUpdateFolder?: ((home: AccountHome) => Promise<void>) | undefined;
    onSignedOut?: (() => Promise<void>) | undefined;
  };
  type EditorCallbacks = {
    onUpdateDisplayName: (displayName: string) => Promise<void>;
    onUpdateAccentColor: (accentColor: string) => Promise<void>;
    onUpdateBinaryPath: (binaryPath: string) => Promise<void>;
    /** Detects the tool again; `strict` (after Install) throws when the check itself fails. */
    onRefreshDetection: (opts?: { strict?: boolean }) => Promise<void>;
    onRefreshModels: () => Promise<void>;
    onModelPrefsChange: (patch: Partial<InstanceModelPrefs>) => void;
    onRemove: () => Promise<void>;
  };
  type Props =
    | (BaseProps & { mode: "list"; modelPrefs?: undefined } & Partial<EditorCallbacks>)
    | (BaseProps & { mode: "editor"; modelPrefs: InstanceModelPrefs } & EditorCallbacks);

  let {
    mode,
    instance,
    detection,
    selected = false,
    daemonOffline = false,
    modelPrefs,
    refreshingModels = false,
    onSelect,
    onToggleEnabled,
    onUpdateDisplayName,
    onUpdateAccentColor,
    onUpdateBinaryPath,
    onUpdateFolder,
    onUpdateModel,
    onRefreshDetection,
    onRefreshModels,
    onModelPrefsChange,
    onRemove,
    onSignedOut,
  }: Props = $props();

  let addingDefault = $state(false);
  let newModel = $state("");
  async function chooseModel(model: string) {
    busy = "model";
    sectionError = null;
    try {
      await onUpdateModel?.(model);
      addingDefault = false;
      newModel = "";
    } catch (e) {
      sectionError = e instanceof Error ? e.message : String(e);
    } finally {
      busy = null;
    }
  }
  let displayNameDraft = $state("");
  let binaryPathDraft = $state("");
  let folderDraft = $state<AccountHome>("system");
  let confirmRemove = $state(false);
  let busy = $state<string | null>(null);
  let sectionError = $state<string | null>(null);

  // Only editor cards receive model preferences, and only the editor branch reads them.
  const prefs = $derived(modelPrefs as InstanceModelPrefs);
  const customModels = $derived(instance.customModels ?? prefs.customModels);
  const meta = $derived(getDriverMeta(instance.driver));
  const folderVariable = $derived(instance.profileEnvVar ?? meta?.profileEnvVar);
  const normalOwner = $derived(normalFolderOwner(providerSettingsStore.instances, instance.driver, instance.instanceId));
  const normalFolder = $derived(normalFolderFor(providerSettingsStore.instances, instance.driver, providerSettingsStore.normalFolders));
  const signIns = $derived(signInsFor(existingSignIns.list, instance.driver, folderVariable));
  const folderToSave = $derived(chosenHome(folderDraft, normalFolder?.folder));
  const statusKey = $derived(getProviderStatusKey(instance, detection));
  const summary = $derived(getProviderSummary(instance, detection));
  const versionLabel = $derived(getProviderVersionLabel(detection?.version));
  const accentStyle = $derived(
    instance.accentColor
      ? `background-color: ${instance.accentColor}22; color: ${instance.accentColor}; border-color: ${instance.accentColor}55;`
      : undefined,
  );

  $effect(() => {
    folderDraft = instance.accountHome ?? "system";
    displayNameDraft = instance.displayName;
    binaryPathDraft = instance.binaryPath ?? "";
    confirmRemove = false;
    sectionError = null;
  });

  async function saveFolder() {
    busy = "folder";
    sectionError = null;
    try {
      await onUpdateFolder?.(folderToSave);
    } catch (e) {
      sectionError = accountFolderErrorMessage(toTransportError(e), meta?.shortLabel ?? instance.displayName,
        providerSettingsStore.instances, "Something went wrong changing this account’s folder. Try again, or choose a different folder.");
    } finally {
      busy = null;
    }
  }

  async function commitDisplayName(): Promise<void> {
    const trimmed = displayNameDraft.trim();
    if (!trimmed) {
      displayNameDraft = instance.displayName;
      return;
    }
    if (trimmed === instance.displayName) return;
    busy = "name";
    sectionError = null;
    try {
      await onUpdateDisplayName!(trimmed);
    } catch (e) {
      sectionError = e instanceof Error ? e.message : String(e);
      displayNameDraft = instance.displayName;
    } finally {
      busy = null;
    }
  }

  /** Saves the path; whether it was saved. */
  async function commitBinaryPath(nextValue?: string): Promise<boolean> {
    const trimmed = (nextValue ?? binaryPathDraft).trim();
    const current = (instance.binaryPath ?? "").trim();
    if (trimmed === current) return true;
    busy = "binary";
    sectionError = null;
    try {
      await onUpdateBinaryPath!(trimmed);
      binaryPathDraft = trimmed;
      return true;
    } catch (e) {
      sectionError = e instanceof Error ? e.message : String(e);
      return false;
    } finally {
      busy = null;
    }
  }

  /** "Choose the file…": the person picks the program; it is saved like a typed path. */
  async function chooseBinaryFile(): Promise<void> {
    sectionError = null;
    try {
      const path = await invoke<string | null>("pick_tool_binary");
      if (!path) return;
      // Saving checks the chosen program; a failed save keeps the saved path in the field.
      if (!(await commitBinaryPath(path))) binaryPathDraft = instance.binaryPath ?? "";
    } catch (e) {
      sectionError = toTransportError(e).message;
    }
  }

  async function toggleEnabled(): Promise<void> {
    busy = "enabled";
    sectionError = null;
    try {
      await onToggleEnabled(!instance.enabled);
    } catch (e) {
      sectionError = e instanceof Error ? e.message : String(e);
    } finally {
      busy = null;
    }
  }

  async function commitAccent(color: string): Promise<void> {
    busy = "accent";
    sectionError = null;
    try {
      await onUpdateAccentColor!(color);
    } catch (e) {
      sectionError = e instanceof Error ? e.message : String(e);
    } finally {
      busy = null;
    }
  }

  async function handleRemove(): Promise<void> {
    busy = "remove";
    sectionError = null;
    try {
      await onRemove!();
      confirmRemove = false;
    } catch (e) {
      sectionError = e instanceof Error ? e.message : String(e);
    } finally {
      busy = null;
    }
  }

  function toggleFavorite(slug: string): void {
    const has = prefs.favoriteModels.includes(slug);
    onModelPrefsChange!({
      favoriteModels: has
        ? prefs.favoriteModels.filter((s) => s !== slug)
        : [...prefs.favoriteModels, slug],
    });
  }

  /** Which half of the account editor is showing. */
  let editorTab = $state<"account" | "models">("account");

  /** The account's secret variable names: Keys reloads when the Environment list changes them. */
  const secretNames = $derived(
    (instance.environment ?? [])
      .filter((r) => r.secret)
      .map((r) => r.name)
      .join(","),
  );

  /** After Keys adds or removes one, the Environment list shows it too. */
  async function reloadInstance(): Promise<void> {
    try {
      const raw = await daemon.request("daemon_call", { op: { op: "provider_account_list", include_removed: false } });
      const list = Array.isArray(raw) ? raw : arr(obj(raw)["accounts"]).length ? arr(obj(raw)["accounts"]) : arr(obj(raw)["instances"]);
      const updated = list.map(normalizeProviderInstance).find((x) => x?.instanceId === instance.instanceId);
      if (updated) providerSettingsStore.upsertInstance(updated);
    } catch {
      // The Environment list catches up on the next refresh.
    }
  }
</script>

{#if mode === "list"}
  <div
    class="flex items-center gap-2 rounded-lg border px-2.5 py-2 transition-colors {selected
      ? 'border-accent/60 bg-surface-2'
      : 'border-line bg-surface hover:border-border hover:bg-hover'}"
    data-testid="provider-list-item-{instance.instanceId}"
    data-selected={selected ? "true" : "false"}
  >
    <button data-testid="provider-select-{instance.instanceId}"
      type="button"
      class="flex min-w-0 flex-1 items-center gap-2.5 text-left"
      aria-current={selected ? "true" : undefined}
      onclick={() => onSelect?.()}
    >
      <span
        class="flex size-7 shrink-0 items-center justify-center rounded-md border border-line bg-surface-2 text-2xs font-semibold text-accent"
        style={accentStyle}
      >
        {(meta?.shortLabel ?? instance.displayName).slice(0, 2).toUpperCase()}
      </span>
      <span class="min-w-0 flex-1">
        <span class="flex items-center gap-1.5">
          <span class="truncate text-xs font-semibold text-fg">{instance.displayName}</span>
          {#if versionLabel}
            <span class="shrink-0 font-mono text-2xs text-faint">{versionLabel}</span>
          {/if}
        </span>
        <span class="mt-0.5 flex items-center gap-1.5 text-2xs text-muted">
          <span class="inline-block size-1.5 shrink-0 rounded-full {PROVIDER_STATUS_DOT_CLASS[statusKey]}"></span>
          <span class="truncate">{summary.headline}</span>
        </span>
      </span>
    </button>

    <button
      type="button"
      role="switch"
      aria-checked={instance.enabled}
      aria-label={instance.enabled ? `Disable ${instance.displayName}` : `Enable ${instance.displayName}`}
      disabled={daemonOffline || busy === "enabled"}
      data-testid="provider-enable-toggle-{instance.instanceId}"
      class="relative inline-flex h-4 w-7 shrink-0 items-center rounded-full transition-colors disabled:opacity-50 {instance.enabled
        ? 'bg-accent'
        : 'bg-raised ring-1 ring-border'}"
      onclick={() => void toggleEnabled()}
    >
      <span
        class="block size-3 rounded-full bg-white shadow transition-transform {instance.enabled
          ? 'translate-x-3.5'
          : 'translate-x-0.5'}"
      ></span>
    </button>
  </div>
{:else}
  <article
    class="card flex flex-col divide-y divide-line overflow-hidden"
    data-testid="provider-editor-{instance.instanceId}"
  >
    <!-- Header -->
    <div class="flex flex-wrap items-start gap-3 p-4">
      <span
        class="flex size-9 shrink-0 items-center justify-center rounded-lg border border-line bg-surface-2 text-xs font-semibold text-accent"
        style={accentStyle}
      >
        {(meta?.shortLabel ?? instance.displayName).slice(0, 2).toUpperCase()}
      </span>
      <div class="min-w-0 flex-1">
        <div class="flex flex-wrap items-center gap-2">
          <h3 class="text-sm font-semibold text-fg">{instance.displayName}</h3>
          <span class="chip text-2xs text-muted">{meta?.label ?? instance.displayName}</span>
          <span class="font-mono text-2xs text-faint">{instance.instanceId}</span>
          {#if versionLabel}
            <span class="chip font-mono text-2xs text-muted">{versionLabel}</span>
          {/if}
        </div>
        <div class="mt-1 flex flex-wrap items-center gap-1.5 text-xs text-muted">
          <span class="inline-block size-2 shrink-0 rounded-full {PROVIDER_STATUS_DOT_CLASS[statusKey]}"></span>
          <span class="font-medium text-fg" data-testid="provider-status-headline">{summary.headline}</span>
          {#if summary.detail}
            <span class="text-muted">· {summary.detail}</span>
          {/if}
        </div>
      </div>

      <div class="flex items-center gap-1.5">
        {#if confirmRemove}
          <button
            type="button"
            class="btn btn-sm btn-danger"
            disabled={daemonOffline || busy === "remove"}
            data-testid="provider-confirm-remove"
            onclick={() => void handleRemove()}
          >
            {busy === "remove" ? "Removing…" : "Confirm remove"}
          </button>
          <button data-testid="provider-remove-cancel-{instance.instanceId}" type="button" class="btn btn-sm btn-ghost" onclick={() => (confirmRemove = false)}>
            Cancel
          </button>
        {:else}
          <button
            type="button"
            class="btn btn-sm btn-ghost text-muted hover:text-danger"
            disabled={daemonOffline || busy !== null}
            data-testid="provider-remove-btn"
            onclick={() => (confirmRemove = true)}
          >
            <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true">
              <polyline points="3 6 5 6 21 6" />
              <path d="M19 6l-1 14a2 2 0 0 1-2 2H8a2 2 0 0 1-2-2L5 6" />
              <path d="M10 11v6M14 11v6M9 6V4a1 1 0 0 1 1-1h4a1 1 0 0 1 1 1v2" />
            </svg>
            Remove
          </button>
        {/if}
      </div>
    </div>

    <div class="px-4 pb-3">
      <AccountLimits id={instance.instanceId} disabled={daemonOffline || (detection?.authState === "required" && !detection.usesApiKey)} />
    </div>

    {#if sectionError}
      <div class="bg-danger/10 px-4 py-2 text-xs text-danger" role="alert">{sectionError}</div>
    {/if}

    <!-- One account, two short pages instead of one long form. -->
    <div class="px-4 py-2.5">
      <div class="seg" role="tablist" aria-label="{instance.displayName} settings">
        <button type="button" role="tab" aria-selected={editorTab === "account"} data-testid="provider-tab-account" onclick={() => (editorTab = "account")}>Sign-in</button>
        <button type="button" role="tab" aria-selected={editorTab === "models"} data-testid="provider-tab-models" onclick={() => (editorTab = "models")}>Models <span class="ms-1 text-faint tabular-nums">{instance.models.length}</span></button>
      </div>
    </div>

    <div class="grid gap-1.5 px-4 py-2">
      <label class="text-xs font-medium" for={"model-" + instance.instanceId}>{i18n.t("accountModel.label")}</label>
      <select data-testid="provider-default-model-{instance.instanceId}" class="field" id={"model-" + instance.instanceId} disabled={daemonOffline || busy === "model"} value={instance.defaultModel ?? ""}
        onchange={(e) => {
          const model = e.currentTarget.value;
          e.currentTarget.value = instance.defaultModel ?? "";
          if (model === "#add") addingDefault = true;
          else void chooseModel(model);
        }}>
        <option value="">{i18n.t("accountModel.auto")}</option>
        {#each instance.models as model (model)}
          <option value={model}>{model}</option>
        {/each}
        <option value="#add">{i18n.t("accountModel.add")}</option>
      </select>
      {#if addingDefault}
        <form class="flex gap-2" onsubmit={(e) => { e.preventDefault(); const model = newModel.trim(); if (model) void chooseModel(model); }}>
          <input {...plainText} data-testid="provider-add-model-input-{instance.instanceId}" class="field" required maxlength="128" aria-label={i18n.t("accountModel.id")} placeholder={i18n.t("accountModel.id")} bind:value={newModel} />
          <button data-testid="provider-add-model-save-{instance.instanceId}" class="btn btn-sm" disabled={busy === "model"}>{i18n.t("accountModel.save")}</button>
        </form>
      {/if}
      {#if instance.enabled && instance.discoveredAtMs === undefined && !daemonOffline}
        <p role="status" class="text-xs text-muted">{i18n.t("accountModel.finding")}</p>
      {/if}
      {#if instance.discoveryError}<p class="text-xs text-warn">{i18n.t("accountModel.failed", {tool: meta?.shortLabel ?? instance.displayName, reason: instance.discoveryError})}</p>{/if}
      {#if instance.catalogBuiltin !== undefined && instance.models.some(m => !customModels.includes(m))}
        <p class="text-xs text-muted">{i18n.t(instance.catalogBuiltin ? "accountModel.builtin" : "accountModel.account")}</p>
      {/if}
    </div>
    {#if editorTab === "account"}
    <!-- Identity: Accent color + Display name + Enabled -->
    <div class="flex flex-wrap items-end gap-3 p-4">
      <div class="flex flex-col gap-1">
        <span class="text-2xs font-medium text-muted">Accent</span>
        <ProviderAccentColorPicker
          displayName={instance.displayName}
          value={instance.accentColor}
          disabled={daemonOffline || busy === "accent"}
          onCommit={(color) => void commitAccent(color)}
        />
      </div>

      <label class="flex min-w-44 flex-1 flex-col gap-1 text-xs">
        <span class="text-2xs font-medium text-muted">Display name</span>
        <input {...plainText}
          type="text"
          class="field !h-8 text-xs"
          disabled={daemonOffline || busy === "name"}
          bind:value={displayNameDraft}
          data-testid="provider-display-name-input"
          onblur={() => void commitDisplayName()}
          onkeydown={(e) => {
            if (e.key === "Enter") {
              e.currentTarget.blur();
            }
          }}
        />
      </label>

      <div class="flex items-center gap-2 pb-1">
        <span class="text-xs text-muted">{instance.enabled ? "Enabled" : "Disabled"}</span>
        <button
          type="button"
          role="switch"
          aria-checked={instance.enabled}
          aria-label="Toggle {instance.displayName} enabled"
          disabled={daemonOffline || busy === "enabled"}
          data-testid="provider-editor-enable-toggle"
          class="relative inline-flex h-5 w-9 shrink-0 items-center rounded-full transition-colors disabled:opacity-50 {instance.enabled
            ? 'bg-accent'
            : 'bg-raised ring-1 ring-border'}"
          onclick={() => void toggleEnabled()}
        >
          <span
            class="block size-3.5 rounded-full bg-white shadow transition-transform {instance.enabled
              ? 'translate-x-4.5'
              : 'translate-x-0.5'}"
          ></span>
        </button>
      </div>
    </div>

    <!-- Sign in section -->
    <div class="p-4">
      {#if instance.driver.startsWith("acpRegistry:") && !folderVariable}
        <p class="mb-3 text-xs text-muted">{t("providers.unknownAccountFolder")}</p>
      {:else if onUpdateFolder && meta}
        <div class="mb-3">
          <!-- Started fresh whenever the saved sign-in changes (a typed path may turn out to be a detected one). -->
          {#key JSON.stringify(instance.accountHome ?? "system")}
            <AccountFolder bind:home={folderDraft} custom={!!folderVariable} toolName={meta.shortLabel} {normalFolder} normalInUse={normalOwner}
              {signIns} instanceId={instance.instanceId} />
          {/key}
          {#if !sameHome(folderToSave, instance.accountHome)}
            {#if signIns.length > 0}<p class="mt-2 text-xs text-muted" data-testid="sign-in-switch-hint">{t("signIn.switchHint")}</p>{/if}
            <button type="button" class="btn btn-sm mt-2" data-testid="save-sign-in" disabled={daemonOffline || !!busy || (typeof folderDraft === "object" && !folderDraft.custom.trim())} onclick={saveFolder}>{signIns.length > 0 ? t("signIn.save") : t("provider.saveFolder")}</button>
          {/if}
        </div>
      {/if}
      {#key instance.accountFolder ?? JSON.stringify(instance.accountHome)}
      <ProviderAuthenticationSection
        {instance}
        {detection}
        {daemonOffline}
        onRefreshDetection={onRefreshDetection!}
        {onSignedOut}
      />
      {/key}
    </div>

    <!-- Runtime / Binary path -->
    <div class="flex flex-col gap-2 p-4">
      <div class="flex items-center justify-between gap-2">
        <div>
          <p class="text-xs font-medium text-fg">CLI binary</p>
          <p class="text-xs text-muted">
            {#if detection?.installed && detection.binaryPath}
              Detected at <code class="font-mono text-fg">{detection.binaryPath}</code>
            {:else if detection && !detection.installed}
              <span class="font-medium text-warn" data-testid="provider-binary-not-found">{t("provider.tool.notFound")}: <code class="font-mono">{detection.binaryName}</code></span>
            {:else}
              Leave blank to find <code class="font-mono text-fg">{detection?.binaryName ?? meta?.defaultBinary ?? instance.displayName}</code> automatically.
            {/if}
          </p>
        </div>
        <button
          type="button"
          class="btn btn-sm btn-ghost !h-7 text-xs"
          disabled={busy !== null}
          data-testid="provider-detect-btn"
          onclick={() => void onRefreshDetection!()}
        >
          <Icon name="refresh" size={12} />Detect
        </button>
      </div>

      {#if detection && !detection.installed}
        <ToolNotFound
          {detection}
          toolLabel={meta?.shortLabel ?? instance.displayName}
          disabled={daemonOffline || busy === "binary"}
          onChooseFile={() => void chooseBinaryFile()}
          onInstalled={() => onRefreshDetection!({ strict: true })}
        />
      {:else if detection?.otherAppCopy}
        <p class="text-xs text-warn" data-testid="provider-other-app-copy">{t("provider.tool.otherAppCopy")}</p>
      {/if}

      <form
        class="flex flex-wrap items-center gap-2"
        onsubmit={(e) => {
          e.preventDefault();
          void commitBinaryPath();
        }}
      >
        <input {...plainText}
          type="text"
          class="field !h-8 min-w-52 flex-1 font-mono text-xs"
          placeholder={detection?.binaryPath ?? meta?.defaultBinary ?? instance.displayName}
          aria-label="CLI binary path"
          disabled={daemonOffline || busy === "binary"}
          bind:value={binaryPathDraft}
          data-testid="provider-binary-input"
          onblur={() => void commitBinaryPath()}
        />
        {#if instance.binaryPath}
          <button data-testid="provider-binary-reset-{instance.instanceId}"
            type="button"
            class="btn btn-sm btn-ghost !h-8 text-xs text-muted"
            disabled={daemonOffline || busy === "binary"}
            onclick={() => void commitBinaryPath("")}
          >
            Auto-detect
          </button>
        {/if}
        <button
          type="submit"
          class="btn btn-sm !h-8 text-xs"
          disabled={daemonOffline || busy === "binary" || binaryPathDraft.trim() === (instance.binaryPath ?? "").trim()}
          data-testid="provider-binary-save"
        >
          Save path
        </button>
      </form>


    </div>

    <ProviderEnvironmentSection {instance} {daemonOffline} />

    <!-- Keys (credential variables from this computer's keychain or a secret provider such as 1Password) -->
    <div class="flex flex-col gap-2 border-b border-line p-4">
      <p class="text-xs font-medium text-fg">Keys</p>
      <AccountSecrets instanceId={instance.instanceId} revision={secretNames} onchange={() => void reloadInstance()} />
    </div>

    {:else}
    <!-- Models -->
    <div class="flex flex-col gap-2 p-4">
      <p class="text-xs font-medium text-fg">Models</p>
      <ProviderModelsSection
        instanceId={instance.instanceId}
        driver={instance.driver}
        discoveredModels={instance.models.filter(model => !customModels.includes(model))}
        {customModels}
        hiddenModels={prefs.hiddenModels}
        favoriteModels={prefs.favoriteModels}
        modelOrder={prefs.modelOrder}
        refreshing={refreshingModels}
        canRefresh={!daemonOffline}
        onRefreshModels={onRefreshModels!}
        onCustomModelsChange={(next) => onModelPrefsChange!({ customModels: next })}
        onHiddenModelsChange={(next) => onModelPrefsChange!({ hiddenModels: next })}
        onToggleFavorite={toggleFavorite}
        onModelOrderChange={(next) => onModelPrefsChange!({ modelOrder: next })}
      />
    </div>
    {/if}
  </article>
{/if}
