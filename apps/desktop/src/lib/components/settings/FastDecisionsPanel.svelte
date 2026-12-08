<!--
  Settings → Automation → Fast decisions (TypeSafe Jev) (Story D12-8).

  Always visible in Settings; off by default until the user saves their own
  TypeSafe key in the OS secret store, accepts consent, and enables a point.
  Split into three short tabs (Setup, Decision points, Recent decisions) so
  every view fits one window without a long scroll.
-->
<script lang="ts">
  import { plainText } from "../../text-entry";
  import { untrack } from "svelte";
  import {
    ACTIVE_DECISION_MODES,
    DECISION_MODE_LABELS,
    DECISION_POINT_IDS,
    DECISION_POINT_META,
    TYPESAFE_KEYS_URL,
    explainDecision,
    hasCalibratedThresholds,
    normalizeKeyStorePlatform,
    type DecisionKeyVerifyResult,
    type DecisionMode,
    type DecisionPointId,
    type DecisionPointPolicy,
  } from "../../decisions/fast-decisions";
  import { i18n } from "../../i18n/i18n.svelte";
  import { openExternal } from "../../shell/open-external";
  import { daemon } from "../../stores/daemon.svelte";
  import Toggle from "../primitives/Toggle.svelte";

  type TabId = "setup" | "points" | "recent";

  let activeTab = $state<TabId>("setup");
  let loading = $state(false);
  let loadError = $state<string | null>(null);
  let keyDraft = $state("");
  let keyBusy = $state<"save" | "clear" | "check" | null>(null);
  let replacingKey = $state(false);
  let confirmingRemove = $state(false);
  let keyError = $state<string | null>(null);
  let keyStatus = $state<string | null>(null);
  let keyCheckResult = $state<DecisionKeyVerifyResult | null>(null);
  let consentAck = $state(false);
  let consentBusy = $state(false);
  let consentError = $state<string | null>(null);
  let contextModeBusy = $state(false);
  let contextModeError = $state<string | null>(null);
  let actBusy = $state(false);
  let actError = $state<string | null>(null);
  let actStatus = $state<string | null>(null);
  let pointBusy = $state<DecisionPointId | null>(null);
  let pointError = $state<string | null>(null);
  let pointStatus = $state<string | null>(null);

  // Compact P3 explicit small/large role model pair drawer.
  let rolePairsOpen = $state(false);
  let pairRole = $state("implementer");
  let pairSmall = $state("");
  let pairLarge = $state("");

  const settings = $derived(daemon.state.fastDecisions);
  const keyPresent = $derived(daemon.state.fastDecisionKeyPresent);
  const keyLast4 = $derived(daemon.state.fastDecisionKeyLast4);
  const canLetAct = $derived(settings.consent && keyPresent === true);
  const keyPlatform = $derived(normalizeKeyStorePlatform(daemon.connection.platform));
  const keyStoreName = $derived(
    keyPlatform === "macos"
      ? i18n.t("fastDecisions.key.store.macos")
      : keyPlatform === "windows"
        ? i18n.t("fastDecisions.key.store.windows")
        : i18n.t("fastDecisions.key.store.linux"),
  );
  const keySavedLabel = $derived(
    keyPlatform === "macos"
      ? i18n.t("fastDecisions.key.saved.macos")
      : keyPlatform === "windows"
        ? i18n.t("fastDecisions.key.saved.windows")
        : i18n.t("fastDecisions.key.saved.linux"),
  );
  const activeCount = $derived(
    DECISION_POINT_IDS.filter((id) => settings.points[id].mode !== "off").length,
  );
  const recentItems = $derived(
    [...daemon.state.decisionEvaluations]
      .reverse()
      .slice(0, 12)
      .map((entry) => ({ entry, view: explainDecision(entry) })),
  );

  function verifyStatusMessage(result: DecisionKeyVerifyResult): string {
    switch (result.status) {
      case "valid":
        return i18n.t("fastDecisions.key.valid");
      case "rejected":
        return i18n.t("fastDecisions.key.rejected");
      case "rate_limited":
        return i18n.t("fastDecisions.key.rateLimited");
      case "missing":
        return i18n.t("fastDecisions.key.missing");
      default:
        return i18n.t("fastDecisions.key.unreachable");
    }
  }

  async function refresh(): Promise<void> {
    loading = true;
    loadError = null;
    try {
      await daemon.loadFastDecisionSettings();
    } catch {
      loadError = "Could not load fast decision settings right now.";
    }
    try {
      await daemon.checkFastDecisionKey();
    } catch (e) {
      daemon.state.fastDecisionKeyPresent = null;
      daemon.state.fastDecisionKeyLast4 = null;
      keyError = e instanceof Error && e.message ? e.message : `Could not access your ${keyStoreName}.`;
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    untrack(() => {
      void refresh();
    });
    return () => {
      // Clear any typed key immediately when leaving this page.
      keyDraft = "";
      replacingKey = false;
      confirmingRemove = false;
    };
  });

  async function saveKey(event: Event): Promise<void> {
    event.preventDefault();
    const trimmed = keyDraft.trim();
    if (!trimmed) {
      keyError = i18n.t("fastDecisions.key.enterFirst");
      return;
    }
    keyBusy = "save";
    keyError = null;
    keyStatus = null;
    keyCheckResult = null;
    try {
      const saved = await daemon.setFastDecisionKey(trimmed);
      keyDraft = "";
      replacingKey = false;
      confirmingRemove = false;
      keyStatus = saved.present ? keySavedLabel : i18n.t("fastDecisions.key.notSaved");
    } catch (e) {
      const fallback = i18n.t("fastDecisions.key.saveError", { store: keyStoreName });
      const raw = e instanceof Error ? e.message : fallback;
      // Guard against echoing the typed key even if a transport error includes request context.
      keyError = raw.includes(trimmed) ? fallback : raw;
    } finally {
      keyBusy = null;
    }
  }

  function startReplaceKey(): void {
    confirmingRemove = false;
    replacingKey = true;
    keyDraft = "";
    keyError = null;
    keyStatus = null;
  }

  function cancelReplaceKey(): void {
    replacingKey = false;
    keyDraft = "";
    keyError = null;
  }

  function requestRemoveKey(): void {
    replacingKey = false;
    keyDraft = "";
    keyError = null;
    confirmingRemove = true;
  }

  function cancelRemoveKey(): void {
    confirmingRemove = false;
  }

  async function confirmRemoveKey(): Promise<void> {
    keyBusy = "clear";
    keyError = null;
    keyStatus = null;
    keyCheckResult = null;
    try {
      await daemon.clearFastDecisionKey();
      keyDraft = "";
      replacingKey = false;
      confirmingRemove = false;
      keyStatus = i18n.t("fastDecisions.key.removed", { store: keyStoreName });
    } catch (e) {
      keyError = e instanceof Error ? e.message : i18n.t("fastDecisions.key.removeError");
    } finally {
      keyBusy = null;
    }
  }

  async function checkSavedKey(): Promise<void> {
    keyBusy = "check";
    keyError = null;
    keyStatus = null;
    keyCheckResult = null;
    try {
      keyCheckResult = await daemon.verifyFastDecisionKey();
    } catch (e) {
      keyError = e instanceof Error && e.message ? e.message : i18n.t("fastDecisions.key.checkError");
    } finally {
      keyBusy = null;
    }
  }

  function openTypeSafeKeys(): void {
    void openExternal(TYPESAFE_KEYS_URL).catch(() => {});
  }

  async function updateConsent(next: boolean): Promise<void> {
    if (next && !consentAck) return;
    consentBusy = true;
    consentError = null;
    try {
      await daemon.setFastDecisionConsent(next);
      if (!next) consentAck = false;
    } catch (e) {
      consentError = e instanceof Error ? e.message : "Could not update consent.";
    } finally {
      consentBusy = false;
    }
  }

  async function updatePrivacyMode(abstractOnly: boolean): Promise<void> {
    contextModeBusy = true;
    contextModeError = null;
    try {
      await daemon.setFastDecisionContextMode(abstractOnly ? "abstract" : "full");
    } catch {
      contextModeError = i18n.t("fastDecisions.contextMode.saveError");
    } finally {
      contextModeBusy = false;
    }
  }

  async function updateActEnabled(next: boolean): Promise<void> {
    if (next && !canLetAct) return;
    actBusy = true;
    actError = null;
    actStatus = null;
    try {
      await daemon.setFastDecisionActEnabled(next);
      actStatus = next
        ? i18n.t("fastDecisions.act.enabledStatus")
        : i18n.t("fastDecisions.act.disabledStatus");
    } catch (e) {
      actError = e instanceof Error ? e.message : i18n.t("fastDecisions.act.saveError");
    } finally {
      actBusy = false;
    }
  }

  /** Resolves true once the daemon confirmed the write, false when it was refused. */
  async function commitPoint(pointId: DecisionPointId, next: DecisionPointPolicy): Promise<boolean> {
    pointBusy = pointId;
    pointError = null;
    pointStatus = null;
    try {
      await daemon.setFastDecisionPoint(pointId, next);
      // Every point ID comes from a DECISION_POINT_META row.
      const meta = DECISION_POINT_META.find((p) => p.id === pointId)!;
      pointStatus = `${meta.label}: ${DECISION_MODE_LABELS[next.mode]}.`;
      return true;
    } catch (e) {
      pointError = e instanceof Error ? e.message : "Could not save this decision setting.";
      return false;
    } finally {
      pointBusy = null;
    }
  }

  function togglePoint(pointId: DecisionPointId, enabled: boolean): void {
    const current = settings.points[pointId];
    // Turning on starts in "Compare only" (observe) and never auto-elevates to automatic use.
    const mode: DecisionMode = enabled ? (current.mode === "off" ? "observe" : current.mode) : "off";
    void commitPoint(pointId, { ...current, mode });
  }

  /** The select offers only active modes, and keeps "act" disabled until thresholds are calibrated. */
  async function changePointMode(pointId: DecisionPointId, select: HTMLSelectElement): Promise<void> {
    const mode = select.value as (typeof ACTIVE_DECISION_MODES)[number];
    if (await commitPoint(pointId, { ...settings.points[pointId], mode })) return;
    // The daemon kept the saved mode; it did not change, so Svelte will not rewrite the
    // select on its own: put the saved mode back.
    const saved = settings.points[pointId].mode;
    select.value = saved !== "off" ? saved : "observe";
  }

  async function saveRolePair(event: Event): Promise<void> {
    event.preventDefault();
    const role = pairRole.trim();
    const small = pairSmall.trim();
    const large = pairLarge.trim();
    if (!role || !small || !large) {
      pointError = "Enter a role, smaller model, and larger model.";
      return;
    }
    const current = settings.points.P3;
    const saved = await commitPoint("P3", {
      ...current,
      role_models: {
        ...current.role_models,
        [role]: { small, large },
      },
    });
    // Keep a refused pair in the form so the person can retry it as typed.
    if (!saved) return;
    pairSmall = "";
    pairLarge = "";
  }

  async function removeRolePair(role: string): Promise<void> {
    const current = settings.points.P3;
    const nextPairs = { ...current.role_models };
    delete nextPairs[role];
    await commitPoint("P3", { ...current, role_models: nextPairs });
  }

  function badgeClass(tone: ReturnType<typeof explainDecision>["tone"]): string {
    switch (tone) {
      case "applied":
        return "bg-ok/15 text-ok";
      case "suggestion":
        return "bg-accent/15 text-accent";
      case "shadow":
        return "bg-surface-2 text-muted";
      case "blocked":
        return "bg-warn/15 text-warn";
      default:
        return "bg-surface-2 text-muted";
    }
  }
</script>

<div class="mx-auto flex max-w-3xl flex-col gap-3 px-6 pb-6" data-testid="fast-decisions-panel">
  <!-- Compact status strip + 3-tab switcher so every view fits one window cleanly. -->
  <div class="flex flex-wrap items-center justify-between gap-2">
    <div class="inline-flex rounded-lg border border-line bg-surface-2 p-0.5 text-xs" role="tablist" aria-label="Fast decisions sections">
      <button
        type="button"
        role="tab"
        aria-selected={activeTab === "setup"}
        class="rounded-md px-3 py-1 font-medium transition-colors {activeTab === 'setup' ? 'bg-surface text-fg shadow-xs' : 'text-muted hover:text-fg'}"
        data-testid="fast-decisions-tab-setup"
        onclick={() => (activeTab = "setup")}
      >
        Setup & consent
      </button>
      <button
        type="button"
        role="tab"
        aria-selected={activeTab === "points"}
        class="rounded-md px-3 py-1 font-medium transition-colors {activeTab === 'points' ? 'bg-surface text-fg shadow-xs' : 'text-muted hover:text-fg'}"
        data-testid="fast-decisions-tab-points"
        onclick={() => (activeTab = "points")}
      >
        Decision points ({activeCount}/{DECISION_POINT_IDS.length})
      </button>
      <button
        type="button"
        role="tab"
        aria-selected={activeTab === "recent"}
        class="rounded-md px-3 py-1 font-medium transition-colors {activeTab === 'recent' ? 'bg-surface text-fg shadow-xs' : 'text-muted hover:text-fg'}"
        data-testid="fast-decisions-tab-recent"
        onclick={() => (activeTab = "recent")}
      >
        Recent decisions
      </button>
    </div>

    <div class="flex items-center gap-2 text-2xs">
      <span
        class="rounded-full px-2 py-0.5 font-medium {settings.consent ? 'bg-ok/15 text-ok' : 'bg-surface-2 text-muted'}"
        data-testid="fast-decisions-consent-pill"
      >
        {settings.consent ? "Consent accepted" : "Consent required"}
      </span>
      <span
        class="rounded-full px-2 py-0.5 font-medium {keyPresent === true ? 'bg-ok/15 text-ok' : 'bg-surface-2 text-muted'}"
        data-testid="fast-decisions-key-pill"
      >
        {#if keyPresent === true}
          Key saved
        {:else if keyPresent === false}
          No key
        {:else}
          Key status unavailable
        {/if}
      </span>
    </div>
  </div>

  {#if loadError}
    <p class="rounded-card border border-danger/30 bg-danger/10 px-3 py-2 text-xs text-danger" role="alert" data-testid="fast-decisions-load-error">
      {loadError}
    </p>
  {/if}

  {#if activeTab === "setup"}
    <section class="card flex flex-col gap-3 p-4" aria-label="Privacy and consent" data-testid="fast-decisions-consent-card">
      <div class="flex items-start justify-between gap-4">
        <div>
          <h3 class="text-[13px] font-semibold">Privacy & consent</h3>
          <p class="mt-1 text-xs leading-relaxed text-fg" data-testid="fast-decisions-consent-text">
            {i18n.t("fastDecisions.consent.text")}
          </p>
          <p class="mt-1 text-2xs leading-relaxed text-muted">
            Fast decisions are optional and stay off until you opt in. Turning consent off stops all TypeSafe requests right away, even if a key is still saved.
          </p>
        </div>
      </div>

      {#if !settings.consent}
        {#if settings.consentOutdated}
          <p class="rounded-lg bg-warn/10 px-3 py-2 text-xs text-fg" role="status" data-testid="fast-decisions-consent-renew">
            {i18n.t("fastDecisions.consent.renew")}
          </p>
        {/if}
        <label class="flex cursor-pointer items-start gap-2 text-xs text-fg">
          <input
            type="checkbox"
            class="mt-0.5"
            bind:checked={consentAck}
            disabled={consentBusy}
            data-testid="fast-decisions-consent-checkbox"
          />
          <span>{i18n.t("fastDecisions.consent.ack")}</span>
        </label>
        <div class="flex items-center gap-2">
          <button
            type="button"
            class="btn-primary h-8 px-3 text-xs"
            disabled={!consentAck || consentBusy}
            data-testid="fast-decisions-consent-accept"
            onclick={() => void updateConsent(true)}
          >
            {consentBusy ? "Saving…" : "Accept consent"}
          </button>
        </div>
      {:else}
        <div class="flex flex-wrap items-center justify-between gap-2 rounded-lg bg-surface-2 px-3 py-2 text-xs">
          <span class="font-medium text-ok">Consent is active. You can choose which decision points to enable.</span>
          <button
            type="button"
            class="btn-ghost h-7 px-2.5 text-xs text-danger"
            disabled={consentBusy}
            data-testid="fast-decisions-consent-revoke"
            onclick={() => void updateConsent(false)}
          >
            {consentBusy ? "Updating…" : "Revoke consent"}
          </button>
        </div>
      {/if}

      {#if consentError}
        <p class="text-xs text-danger" role="alert" data-testid="fast-decisions-consent-error">{consentError}</p>
      {/if}

      <label class="flex cursor-pointer items-start gap-2 border-t border-line pt-3 text-xs text-fg">
        <input
          type="checkbox"
          class="mt-0.5"
          checked={settings.contextMode === "abstract"}
          disabled={contextModeBusy}
          data-testid="fast-decisions-privacy-mode"
          onchange={(e) => void updatePrivacyMode(e.currentTarget.checked)}
        />
        <span>
          <span class="font-medium">{i18n.t("fastDecisions.contextMode.title")}</span>
          <span class="mt-0.5 block text-2xs leading-relaxed text-muted">{i18n.t("fastDecisions.contextMode.description")}</span>
        </span>
      </label>
      {#if contextModeError}
        <p class="text-xs text-danger" role="alert" data-testid="fast-decisions-privacy-mode-error">{contextModeError}</p>
      {/if}
    </section>

    <section class="card flex flex-col gap-3 p-4" aria-label="TypeSafe API key" data-testid="fast-decisions-key-card">
      <div class="flex flex-wrap items-start justify-between gap-2">
        <div>
          <h3 class="text-[13px] font-semibold">TypeSafe API key</h3>
          <p class="text-xs text-muted">
            Stored only in your {keyStoreName} and never shown back or written to config files.
          </p>
        </div>
        <button
          type="button"
          class="btn-ghost h-7 shrink-0 px-2.5 text-xs text-accent"
          data-testid="fast-decisions-get-key"
          onclick={openTypeSafeKeys}
        >
          {i18n.t("fastDecisions.key.getKey")} ↗
        </button>
      </div>

      {#if keyPresent === true}
        <div
          class="flex flex-wrap items-center justify-between gap-2 rounded-lg bg-surface-2 px-3 py-2 text-xs"
          data-testid="fast-decisions-key-saved-summary"
        >
          <div class="flex flex-wrap items-center gap-2">
            <span class="font-medium text-ok" data-testid="fast-decisions-key-saved-label">{keySavedLabel}</span>
            {#if keyLast4}
              <span class="rounded bg-surface px-1.5 py-0.5 font-mono text-2xs text-muted" data-testid="fast-decisions-key-last4">
                {i18n.t("fastDecisions.key.endingIn", { last4: keyLast4 })}
              </span>
            {/if}
          </div>
          <div class="flex flex-wrap items-center gap-1.5">
            <button
              type="button"
              class="btn-ghost h-7 px-2.5 text-xs"
              disabled={keyBusy !== null}
              data-testid="fast-decisions-key-check"
              onclick={() => void checkSavedKey()}
            >
              {keyBusy === "check" ? i18n.t("fastDecisions.key.checking") : i18n.t("fastDecisions.key.check")}
            </button>
            <button
              type="button"
              class="btn-ghost h-7 px-2.5 text-xs"
              disabled={keyBusy !== null}
              data-testid="fast-decisions-key-replace"
              onclick={startReplaceKey}
            >
              {i18n.t("fastDecisions.key.replace")}
            </button>
            <button
              type="button"
              class="btn-ghost h-7 px-2.5 text-xs text-danger"
              disabled={keyBusy !== null}
              data-testid="fast-decisions-key-clear"
              onclick={requestRemoveKey}
            >
              {keyBusy === "clear" ? i18n.t("fastDecisions.key.removing") : i18n.t("fastDecisions.key.remove")}
            </button>
          </div>
        </div>

        {#if confirmingRemove}
          <div
            class="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-danger/30 bg-danger/10 px-3 py-2 text-xs"
            role="alert"
            data-testid="fast-decisions-key-remove-confirm"
          >
            <span class="text-fg">{i18n.t("fastDecisions.key.removeConfirm", { store: keyStoreName })}</span>
            <div class="flex items-center gap-1.5">
              <button
                type="button"
                class="btn-ghost h-7 px-2.5 text-xs"
                disabled={keyBusy !== null}
                data-testid="fast-decisions-key-clear-cancel"
                onclick={cancelRemoveKey}
              >
                {i18n.t("fastDecisions.key.cancel")}
              </button>
              <button
                type="button"
                class="btn-primary h-7 bg-danger px-2.5 text-xs text-white"
                disabled={keyBusy !== null}
                data-testid="fast-decisions-key-clear-confirm"
                onclick={() => void confirmRemoveKey()}
              >
                {keyBusy === "clear" ? i18n.t("fastDecisions.key.removing") : i18n.t("fastDecisions.key.removeConfirmAction")}
              </button>
            </div>
          </div>
        {/if}
      {/if}

      {#if keyPresent !== true || replacingKey}
        <form class="flex items-center gap-2" onsubmit={(e) => void saveKey(e)}>
          <input {...plainText}
            type="password"
            class="field h-8 flex-1 text-xs"
            placeholder={keyPresent === true ? "Enter a new key to replace the saved one" : "Paste your TypeSafe API key"}
            aria-label="TypeSafe API key"
            autocomplete="off"
            bind:value={keyDraft}
            disabled={keyBusy !== null}
            data-testid="fast-decisions-key-input"
          />
          <button
            type="submit"
            class="btn-primary h-8 shrink-0 px-3 text-xs"
            disabled={keyBusy !== null || keyDraft.trim().length === 0}
            data-testid="fast-decisions-key-save"
          >
            {keyBusy === "save" ? i18n.t("fastDecisions.key.saving") : i18n.t("fastDecisions.key.save")}
          </button>
          {#if replacingKey}
            <button
              type="button"
              class="btn-ghost h-8 shrink-0 px-2.5 text-xs"
              disabled={keyBusy !== null}
              data-testid="fast-decisions-key-replace-cancel"
              onclick={cancelReplaceKey}
            >
              {i18n.t("fastDecisions.key.cancel")}
            </button>
          {/if}
        </form>
      {/if}

      {#if keyCheckResult}
        <p
          class="text-xs {keyCheckResult.valid ? 'text-ok' : 'text-danger'}"
          role={keyCheckResult.valid ? "status" : "alert"}
          data-testid="fast-decisions-key-check-result"
        >
          {verifyStatusMessage(keyCheckResult)}
        </p>
      {/if}
      {#if keyStatus}
        <p class="text-xs text-ok" role="status" data-testid="fast-decisions-key-status">{keyStatus}</p>
      {/if}
      {#if keyError}
        <p class="text-xs text-danger" role="alert" data-testid="fast-decisions-key-error">{keyError}</p>
      {/if}
    </section>

    <section
      class="card flex flex-col gap-2 p-4"
      aria-label={i18n.t("fastDecisions.act.title")}
      data-testid="fast-decisions-act-card"
    >
      <Toggle
        testId="fast-decisions-act-toggle"
        label={i18n.t("fastDecisions.act.title")}
        hint={canLetAct ? i18n.t("fastDecisions.act.description") : i18n.t("fastDecisions.act.requiresSetup")}
        checked={canLetAct && settings.actEnabled}
        disabled={!canLetAct || actBusy}
        onchange={(v) => void updateActEnabled(v)}
      />
      {#if !canLetAct}
        <p class="text-2xs leading-relaxed text-muted" data-testid="fast-decisions-act-hint">
          {i18n.t("fastDecisions.act.description")}
        </p>
      {/if}
      {#if actStatus}
        <p class="text-xs text-ok" role="status" data-testid="fast-decisions-act-status">{actStatus}</p>
      {/if}
      {#if actError}
        <p class="text-xs text-danger" role="alert" data-testid="fast-decisions-act-error">{actError}</p>
      {/if}
    </section>
  {:else if activeTab === "points"}
    {#if !settings.consent}
      <div class="rounded-card border border-line bg-surface-2 px-3.5 py-2.5 text-xs text-muted" data-testid="fast-decisions-consent-gate-notice">
        Accept consent in
        <button data-testid="fast-decisions-open-setup" type="button" class="font-medium text-accent underline underline-offset-2" onclick={() => (activeTab = "setup")}>
          Setup & consent
        </button>
        before turning on any decision point.
      </div>
    {:else if keyPresent === false}
      <div class="rounded-card border border-line bg-surface-2 px-3.5 py-2.5 text-xs text-muted" data-testid="fast-decisions-missing-key-notice">
        No TypeSafe key is saved yet. Your choices below are stored, and nothing will contact TypeSafe until you add a key in
        <button data-testid="fast-decisions-open-setup-key" type="button" class="font-medium text-accent underline underline-offset-2" onclick={() => (activeTab = "setup")}>
          Setup & consent
        </button>.
      </div>
    {:else if keyPresent === null && !loading}
      <div class="rounded-card border border-line bg-surface-2 px-3.5 py-2.5 text-xs text-muted" data-testid="fast-decisions-key-unavailable-notice">
        Keychain status is currently unavailable. Tamma will stay on its standard rules until a key is readable.
      </div>
    {/if}

    <section class="card divide-y divide-line" aria-label="Decision points" data-testid="fast-decisions-points-list">
      {#each DECISION_POINT_META as point (point.id)}
        {@const policy = settings.points[point.id]}
        {@const enabled = policy.mode !== "off"}
        {@const calibrated = hasCalibratedThresholds(policy)}
        {@const busy = pointBusy === point.id}
        <div class="flex flex-col gap-1.5 px-3.5 py-2" data-testid="fast-decision-point-{point.id}">
          <div class="flex flex-wrap items-center justify-between gap-2">
            <div class="min-w-0 flex-1">
              <Toggle
                testId="fast-decisions-point-toggle-{point.id}"
                label={point.label}
                hint={point.description}
                checked={enabled}
                disabled={!settings.consent || busy}
                onchange={(v) => togglePoint(point.id, v)}
              />
              {#if point.fullOnly}
                <p class="mt-0.5 text-2xs text-muted" data-testid="fast-decision-full-only-{point.id}">
                  {i18n.t("fastDecisions.points.fullOnly")}
                </p>
              {/if}
            </div>
            <div class="flex shrink-0 items-center gap-1.5">
              {#if point.id === "P3"}
                <button
                  type="button"
                  class="btn-ghost h-7 px-2 text-2xs"
                  aria-expanded={rolePairsOpen}
                  data-testid="fast-decision-p3-pairs-toggle"
                  onclick={() => (rolePairsOpen = !rolePairsOpen)}
                >
                  Model pairs ({Object.keys(policy.role_models).length})
                </button>
              {/if}
              <select
                class="field !h-7 !w-40 text-xs"
                aria-label="{point.label} mode"
                value={enabled ? policy.mode : "observe"}
                disabled={!settings.consent || !enabled || busy}
                data-testid="fast-decision-mode-{point.id}"
                onchange={(e) => void changePointMode(point.id, e.currentTarget)}
              >
                {#each ACTIVE_DECISION_MODES as mode (mode)}
                  <option
                    value={mode}
                    disabled={mode === "act" && !calibrated && policy.mode !== "act"}
                  >
                    {DECISION_MODE_LABELS[mode]}{mode === "act" && !calibrated ? " (needs calibration)" : ""}
                  </option>
                {/each}
              </select>
            </div>
          </div>

          {#if point.id === "P3" && rolePairsOpen}
            <div class="mb-1 rounded-lg border border-line bg-surface-2 p-2.5 text-xs" data-testid="fast-decision-p3-pairs-panel">
              <p class="mb-2 text-2xs text-muted">
                Choose the smaller and larger model pair for a role. Tamma only picks models allowed by that role's rules.
              </p>
              {#if Object.keys(policy.role_models).length > 0}
                <ul class="mb-2 flex flex-col gap-1">
                  {#each Object.entries(policy.role_models) as [role, pair] (role)}
                    <li class="flex items-center justify-between gap-2 rounded bg-surface px-2 py-1 text-2xs" data-testid="fast-decision-p3-pair-{role}">
                      <span class="truncate"><strong class="font-medium">{role}</strong>: {pair.small} / {pair.large}</span>
                      <button data-testid="fast-decision-p3-pair-remove-{role}"
                        type="button"
                        class="text-danger hover:underline"
                        disabled={!settings.consent || busy}
                        onclick={() => void removeRolePair(role)}
                      >
                        Remove
                      </button>
                    </li>
                  {/each}
                </ul>
              {/if}
              <form class="grid grid-cols-4 gap-1.5" onsubmit={(e) => void saveRolePair(e)}>
                <input {...plainText}
                  type="text"
                  class="field !h-7 text-2xs"
                  placeholder="Role (e.g. coder)"
                  aria-label="Role name"
                  bind:value={pairRole}
                  disabled={!settings.consent || busy}
                  data-testid="fast-decision-p3-role-input"
                />
                <input {...plainText}
                  type="text"
                  class="field !h-7 text-2xs"
                  placeholder="Small model"
                  aria-label="Small model"
                  bind:value={pairSmall}
                  disabled={!settings.consent || busy}
                  data-testid="fast-decision-p3-small-input"
                />
                <input {...plainText}
                  type="text"
                  class="field !h-7 text-2xs"
                  placeholder="Large model"
                  aria-label="Large model"
                  bind:value={pairLarge}
                  disabled={!settings.consent || busy}
                  data-testid="fast-decision-p3-large-input"
                />
                <button
                  type="submit"
                  class="btn-primary h-7 px-2 text-2xs"
                  disabled={!settings.consent || busy || !pairRole.trim() || !pairSmall.trim() || !pairLarge.trim()}
                  data-testid="fast-decision-p3-pair-save"
                >
                  Save pair
                </button>
              </form>
            </div>
          {/if}
        </div>
      {/each}
    </section>

    {#if pointStatus}
      <p class="text-xs text-ok" role="status" data-testid="fast-decisions-point-status">{pointStatus}</p>
    {/if}
    {#if pointError}
      <p class="text-xs text-danger" role="alert" data-testid="fast-decisions-point-error">{pointError}</p>
    {/if}
  {:else}
    <section class="card flex flex-col divide-y divide-line" aria-label="Recent decisions" data-testid="fast-decisions-recent-list">
      {#if recentItems.length === 0}
        <div class="px-4 py-6 text-center text-xs text-muted" data-testid="fast-decisions-recent-empty">
          <p class="font-medium text-fg">No fast decisions recorded yet.</p>
          <p class="mt-1">
            {#if !settings.consent || keyPresent !== true || activeCount === 0}
              When consent is accepted, a key is saved, and at least one decision point is on, each decision will appear here in plain English.
            {:else}
              Decisions will appear here in plain English as Tamma runs your next tasks.
            {/if}
          </p>
        </div>
      {:else}
        {#each recentItems as { entry, view } (entry.id)}
          <article class="flex flex-col gap-1 px-4 py-2.5" data-testid="fast-decision-item-{entry.id}">
            <div class="flex items-center justify-between gap-2 text-2xs">
              <div class="flex items-center gap-2">
                <span class="font-medium text-fg">{view.pointLabel}</span>
                <span class="rounded-full px-2 py-0.5 font-medium {badgeClass(view.tone)}" data-testid="fast-decision-badge-{entry.id}">
                  {view.badge}
                </span>
              </div>
              <span class="text-faint tabular-nums">{i18n.time(entry.at)}</span>
            </div>
            <p class="text-xs leading-relaxed text-fg" data-testid="fast-decision-explanation-{entry.id}">
              {view.sentence}
            </p>
          </article>
        {/each}
      {/if}
    </section>
  {/if}
</div>
