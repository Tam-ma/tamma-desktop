<!--
  Provider instance card supporting master-list row (`mode="list"`) and detail
  editor (`mode="editor"`), modeled on T3 Code's ProviderInstanceCard.
  CLI subscriptions only — no API-key fields or credential-vault controls.
-->
<script lang="ts">
  import { i18n } from "../../../i18n/i18n.svelte";
  import Icon from "../../primitives/Icon.svelte";
  import ProviderAccentColorPicker from "./ProviderAccentColorPicker.svelte";
  import ProviderAuthenticationSection from "./ProviderAuthenticationSection.svelte";
  import ProviderModelsSection from "./ProviderModelsSection.svelte";
  import { getDriverMeta } from "./providerDriverMeta";
  import {
    getProviderStatusKey,
    getProviderSummary,
    getProviderVersionLabel,
    PROVIDER_STATUS_DOT_CLASS,
    type ProviderDetection,
    type ProviderInstance,
  } from "./providerStatus";
  import type { InstanceModelPrefs } from "./providerStore.svelte";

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
    onRefreshDetection,
    onRefreshModels,
    onModelPrefsChange,
    onRemove,
    onSignedOut,
  }: {
    mode: "list" | "editor";
    instance: ProviderInstance;
    detection: ProviderDetection | undefined;
    selected?: boolean;
    daemonOffline?: boolean;
    modelPrefs: InstanceModelPrefs;
    refreshingModels?: boolean;
    onSelect?: (() => void) | undefined;
    onToggleEnabled: (enabled: boolean) => Promise<void>;
    onUpdateDisplayName: (displayName: string) => Promise<void>;
    onUpdateAccentColor: (accentColor: string) => Promise<void>;
    onUpdateBinaryPath: (binaryPath: string) => Promise<void>;
    onRefreshDetection: () => Promise<void>;
    onRefreshModels: () => Promise<void>;
    onModelPrefsChange: (patch: Partial<InstanceModelPrefs>) => void;
    onRemove: () => Promise<void>;
    onSignedOut?: (() => Promise<void>) | undefined;
  } = $props();

  let displayNameDraft = $state("");
  let binaryPathDraft = $state("");
  let confirmRemove = $state(false);
  let busy = $state<string | null>(null);
  let sectionError = $state<string | null>(null);

  const meta = $derived(getDriverMeta(instance.driver));
  const statusKey = $derived(getProviderStatusKey(instance, detection));
  const summary = $derived(getProviderSummary(instance, detection));
  const versionLabel = $derived(getProviderVersionLabel(detection?.version));
  const accentStyle = $derived(
    instance.accentColor
      ? `background-color: ${instance.accentColor}22; color: ${instance.accentColor}; border-color: ${instance.accentColor}55;`
      : undefined,
  );

  $effect(() => {
    displayNameDraft = instance.displayName;
    binaryPathDraft = instance.binaryPath ?? "";
    confirmRemove = false;
    sectionError = null;
  });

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
      await onUpdateDisplayName(trimmed);
    } catch (e) {
      sectionError = e instanceof Error ? e.message : String(e);
      displayNameDraft = instance.displayName;
    } finally {
      busy = null;
    }
  }

  async function commitBinaryPath(nextValue?: string): Promise<void> {
    const trimmed = (nextValue ?? binaryPathDraft).trim();
    const current = (instance.binaryPath ?? "").trim();
    if (trimmed === current) return;
    busy = "binary";
    sectionError = null;
    try {
      await onUpdateBinaryPath(trimmed);
      binaryPathDraft = trimmed;
    } catch (e) {
      sectionError = e instanceof Error ? e.message : String(e);
    } finally {
      busy = null;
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
      await onUpdateAccentColor(color);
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
      await onRemove();
      confirmRemove = false;
    } catch (e) {
      sectionError = e instanceof Error ? e.message : String(e);
    } finally {
      busy = null;
    }
  }

  function toggleFavorite(slug: string): void {
    const has = modelPrefs.favoriteModels.includes(slug);
    onModelPrefsChange({
      favoriteModels: has
        ? modelPrefs.favoriteModels.filter((s) => s !== slug)
        : [...modelPrefs.favoriteModels, slug],
    });
  }

  /** Which half of the account editor is showing. */
  let editorTab = $state<"account" | "models">("account");
</script>

{#if mode === "list"}
  <div
    class="flex items-center gap-2 rounded-lg border px-2.5 py-2 transition-colors {selected
      ? 'border-accent/60 bg-surface-2'
      : 'border-line bg-surface hover:border-border hover:bg-hover'}"
    data-testid="provider-list-item-{instance.instanceId}"
    data-selected={selected ? "true" : "false"}
  >
    <button
      type="button"
      class="flex min-w-0 flex-1 items-center gap-2.5 text-left"
      aria-current={selected ? "true" : undefined}
      onclick={() => onSelect?.()}
    >
      <span
        class="flex size-7 shrink-0 items-center justify-center rounded-md border border-line bg-surface-2 text-2xs font-semibold text-accent"
        style={accentStyle}
      >
        {(meta?.shortLabel ?? instance.driver).slice(0, 2).toUpperCase()}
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
      aria-label={instance.enabled ? i18n.t("providers.card.disable", { name: instance.displayName }) : i18n.t("providers.card.enable", { name: instance.displayName })}
      disabled={daemonOffline || busy === "enabled"}
      data-testid="provider-enable-toggle-{instance.instanceId}"
      class="relative inline-flex h-4 w-7 shrink-0 items-center rounded-full transition-colors disabled:opacity-50 {instance.enabled
        ? 'bg-accent'
        : 'bg-raised ring-1 ring-border'}"
      onclick={() => void toggleEnabled()}
    >
      <span
        class="block size-3 rounded-full bg-white shadow transition-transform {instance.enabled
          ? 'translate-x-3.5 rtl:-translate-x-3.5'
          : 'translate-x-0.5 rtl:-translate-x-0.5'}"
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
        {(meta?.shortLabel ?? instance.driver).slice(0, 2).toUpperCase()}
      </span>
      <div class="min-w-0 flex-1">
        <div class="flex flex-wrap items-center gap-2">
          <h3 class="text-sm font-semibold text-fg">{instance.displayName}</h3>
          <span class="chip text-2xs text-muted">{meta?.label ?? instance.driver}</span>
          <span class="font-mono text-2xs text-faint" dir="ltr">{instance.instanceId}</span>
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
            {busy === "remove" ? i18n.t("providers.card.removing") : i18n.t("providers.card.confirmRemove")}
          </button>
          <button type="button" class="btn btn-sm btn-ghost" onclick={() => (confirmRemove = false)}>
            {i18n.t("common.cancel")}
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
            {i18n.t("common.remove")}
          </button>
        {/if}
      </div>
    </div>

    {#if sectionError}
      <div class="bg-danger/10 px-4 py-2 text-xs text-danger" role="alert">{sectionError}</div>
    {/if}

    <!-- One account, two short pages instead of one long form. -->
    <div class="px-4 py-2.5">
      <div class="seg" role="tablist" aria-label={i18n.t("providers.card.settings", { name: instance.displayName })}>
        <button type="button" role="tab" aria-selected={editorTab === "account"} data-testid="provider-tab-account" onclick={() => (editorTab = "account")}>{i18n.t("providers.card.tab.signIn")}</button>
        <button type="button" role="tab" aria-selected={editorTab === "models"} data-testid="provider-tab-models" onclick={() => (editorTab = "models")}>{i18n.t("providers.models")} <span class="ms-1 text-faint tabular-nums">{i18n.number(instance.models.length)}</span></button>
      </div>
    </div>

    {#if editorTab === "account"}
    <!-- Identity: Accent color + Display name + Enabled -->
    <div class="flex flex-wrap items-end gap-3 p-4">
      <div class="flex flex-col gap-1">
        <span class="text-2xs font-medium text-muted">{i18n.t("providers.accent.title")}</span>
        <ProviderAccentColorPicker
          displayName={instance.displayName}
          value={instance.accentColor}
          disabled={daemonOffline || busy === "accent"}
          onCommit={(color) => void commitAccent(color)}
        />
      </div>

      <label class="flex min-w-44 flex-1 flex-col gap-1 text-xs">
        <span class="text-2xs font-medium text-muted">{i18n.t("providers.displayName")}</span>
        <input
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
        <span class="text-xs text-muted">{instance.enabled ? i18n.t("providers.card.enabled") : i18n.t("providers.status.disabled")}</span>
        <button
          type="button"
          role="switch"
          aria-checked={instance.enabled}
          aria-label={i18n.t("providers.card.toggle", { name: instance.displayName })}
          disabled={daemonOffline || busy === "enabled"}
          data-testid="provider-editor-enable-toggle"
          class="relative inline-flex h-5 w-9 shrink-0 items-center rounded-full transition-colors disabled:opacity-50 {instance.enabled
            ? 'bg-accent'
            : 'bg-raised ring-1 ring-border'}"
          onclick={() => void toggleEnabled()}
        >
          <span
            class="block size-3.5 rounded-full bg-white shadow transition-transform {instance.enabled
              ? 'translate-x-4.5 rtl:-translate-x-4.5'
              : 'translate-x-0.5 rtl:-translate-x-0.5'}"
          ></span>
        </button>
      </div>
    </div>

    <!-- Sign in section -->
    <div class="p-4">
      <ProviderAuthenticationSection
        {instance}
        {detection}
        {daemonOffline}
        {onRefreshDetection}
        {onSignedOut}
      />
    </div>

    <!-- Runtime / Binary path -->
    <div class="flex flex-col gap-2 p-4">
      <div class="flex items-center justify-between gap-2">
        <div>
          <p class="text-xs font-medium text-fg">{i18n.t("providers.binary.title")}</p>
          <p class="text-xs text-muted">
            {#if detection?.installed && detection.binaryPath}
              {i18n.t("providers.binary.foundAt")} <code class="font-mono text-fg">{detection.binaryPath}</code>
            {:else}
              {i18n.t("providers.binary.blank")} <code class="font-mono text-fg">{meta?.defaultBinary ?? instance.driver}</code>
            {/if}
          </p>
        </div>
        <button
          type="button"
          class="btn btn-sm btn-ghost !h-7 text-xs"
          disabled={busy !== null}
          data-testid="provider-detect-btn"
          onclick={() => void onRefreshDetection()}
        >
          <Icon name="refresh" size={12} />{i18n.t("providers.binary.detect")}
        </button>
      </div>

      <form
        class="flex flex-wrap items-center gap-2"
        onsubmit={(e) => {
          e.preventDefault();
          void commitBinaryPath();
        }}
      >
        <input
          type="text"
          class="field !h-8 min-w-52 flex-1 font-mono text-xs"
          placeholder={detection?.binaryPath ?? meta?.defaultBinary ?? instance.driver}
          dir="ltr"
          aria-label={i18n.t("providers.binary.path")}
          spellcheck="false"
          disabled={daemonOffline || busy === "binary"}
          bind:value={binaryPathDraft}
          data-testid="provider-binary-input"
          onblur={() => void commitBinaryPath()}
        />
        {#if instance.binaryPath}
          <button
            type="button"
            class="btn btn-sm btn-ghost !h-8 text-xs text-muted"
            disabled={daemonOffline || busy === "binary"}
            onclick={() => void commitBinaryPath("")}
          >
            {i18n.t("providers.binary.auto")}
          </button>
        {/if}
        <button
          type="submit"
          class="btn btn-sm !h-8 text-xs"
          disabled={daemonOffline || busy === "binary" || binaryPathDraft.trim() === (instance.binaryPath ?? "").trim()}
          data-testid="provider-binary-save"
        >
          {i18n.t("providers.binary.save")}
        </button>
      </form>


    </div>

    {:else}
    <!-- Models -->
    <div class="flex flex-col gap-2 p-4">
      <p class="text-xs font-medium text-fg">{i18n.t("providers.models")}</p>
      <ProviderModelsSection
        instanceId={instance.instanceId}
        driver={instance.driver}
        discoveredModels={instance.models}
        customModels={modelPrefs.customModels}
        hiddenModels={modelPrefs.hiddenModels}
        favoriteModels={modelPrefs.favoriteModels}
        modelOrder={modelPrefs.modelOrder}
        refreshing={refreshingModels}
        canRefresh={!daemonOffline}
        {onRefreshModels}
        onCustomModelsChange={(next) => onModelPrefsChange({ customModels: next })}
        onHiddenModelsChange={(next) => onModelPrefsChange({ hiddenModels: next })}
        onToggleFavorite={toggleFavorite}
        onModelOrderChange={(next) => onModelPrefsChange({ modelOrder: next })}
      />
    </div>
    {/if}
  </article>
{/if}
