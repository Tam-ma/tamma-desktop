<!--
  Settings → Advanced → Fast decisions (TypeSafe Jev) (Story D12-8).

  Only mounted when the host enabled the experimental `jev` launch flag.
  Split into three short tabs (Setup, Decision points, Recent decisions) so
  every view fits one window without a long scroll.
-->
<script lang="ts">
  import { untrack } from "svelte";
  import {
    ACTIVE_DECISION_MODES,
    DECISION_MODE_LABELS,
    DECISION_POINT_IDS,
    DECISION_POINT_META,
    FAST_DECISIONS_CONSENT_TEXT,
    explainDecision,
    hasCalibratedThresholds,
    type DecisionMode,
    type DecisionPointId,
    type DecisionPointPolicy,
  } from "../../decisions/fast-decisions";
  import { i18n } from "../../i18n/i18n.svelte";
  import { daemon } from "../../stores/daemon.svelte";
  import Toggle from "../primitives/Toggle.svelte";

  type TabId = "setup" | "points" | "recent";

  let activeTab = $state<TabId>("setup");
  let loading = $state(false);
  let loadError = $state<string | null>(null);
  let keyDraft = $state("");
  let keyBusy = $state<"save" | "clear" | null>(null);
  let keyError = $state<string | null>(null);
  let keyStatus = $state<string | null>(null);
  let consentAck = $state(false);
  let consentBusy = $state(false);
  let consentError = $state<string | null>(null);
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
  const activeCount = $derived(
    DECISION_POINT_IDS.filter((id) => settings.points[id].mode !== "off").length,
  );
  const recentItems = $derived(
    [...daemon.state.decisionEvaluations]
      .reverse()
      .slice(0, 12)
      .map((entry) => ({ entry, view: explainDecision(entry) })),
  );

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
      keyError = e instanceof Error && e.message ? e.message : "Could not access the system keychain.";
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
    };
  });

  async function saveKey(event: Event): Promise<void> {
    event.preventDefault();
    const trimmed = keyDraft.trim();
    if (!trimmed) {
      keyError = "Enter a TypeSafe key first.";
      return;
    }
    keyBusy = "save";
    keyError = null;
    keyStatus = null;
    try {
      const present = await daemon.setFastDecisionKey(trimmed);
      keyDraft = "";
      keyStatus = present ? "Key saved in your system keychain." : "Key was not saved.";
    } catch (e) {
      const raw = e instanceof Error ? e.message : "Could not save the key to your system keychain.";
      // Guard against echoing the typed key even if a transport error includes request context.
      keyError = raw.includes(trimmed) ? "Could not save the key to your system keychain." : raw;
    } finally {
      keyBusy = null;
    }
  }

  async function removeKey(): Promise<void> {
    keyBusy = "clear";
    keyError = null;
    keyStatus = null;
    try {
      await daemon.clearFastDecisionKey();
      keyDraft = "";
      keyStatus = "Key removed from your system keychain.";
    } catch (e) {
      keyError = e instanceof Error ? e.message : "Could not remove the saved key.";
    } finally {
      keyBusy = null;
    }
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

  async function commitPoint(pointId: DecisionPointId, next: DecisionPointPolicy): Promise<void> {
    pointBusy = pointId;
    pointError = null;
    pointStatus = null;
    try {
      await daemon.setFastDecisionPoint(pointId, next);
      const meta = DECISION_POINT_META.find((p) => p.id === pointId);
      pointStatus = `${meta?.label ?? pointId}: ${DECISION_MODE_LABELS[next.mode]}.`;
    } catch (e) {
      pointError = e instanceof Error ? e.message : "Could not save this decision setting.";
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

  function changePointMode(pointId: DecisionPointId, rawMode: string): void {
    const current = settings.points[pointId];
    if (rawMode !== "observe" && rawMode !== "recommend" && rawMode !== "act") return;
    if (rawMode === "act" && !hasCalibratedThresholds(current)) {
      pointError = "Automatic use needs calibrated thresholds for this point first.";
      return;
    }
    void commitPoint(pointId, { ...current, mode: rawMode });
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
    await commitPoint("P3", {
      ...current,
      role_models: {
        ...current.role_models,
        [role]: { small, large },
      },
    });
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
        Decision points ({activeCount}/7)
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
            {FAST_DECISIONS_CONSENT_TEXT}
          </p>
          <p class="mt-1 text-2xs leading-relaxed text-muted">
            Fast decisions are optional and stay off until you opt in. Turning consent off stops all TypeSafe requests right away, even if a key is still saved.
          </p>
        </div>
      </div>

      {#if !settings.consent}
        <label class="flex cursor-pointer items-start gap-2 text-xs text-fg">
          <input
            type="checkbox"
            class="mt-0.5"
            bind:checked={consentAck}
            disabled={consentBusy}
            data-testid="fast-decisions-consent-checkbox"
          />
          <span>I understand and allow short summaries to be sent to TypeSafe for the decision points I turn on.</span>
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
    </section>

    <section class="card flex flex-col gap-2.5 p-4" aria-label="TypeSafe API key" data-testid="fast-decisions-key-card">
      <div class="flex items-center justify-between gap-2">
        <div>
          <h3 class="text-[13px] font-semibold">TypeSafe API key</h3>
          <p class="text-xs text-muted">
            Stored only in your system keychain and never shown back or written to config files.
          </p>
        </div>
        {#if keyPresent === true}
          <button
            type="button"
            class="btn-ghost h-7 px-2.5 text-xs text-danger"
            disabled={keyBusy !== null}
            data-testid="fast-decisions-key-clear"
            onclick={() => void removeKey()}
          >
            {keyBusy === "clear" ? "Removing…" : "Remove key"}
          </button>
        {/if}
      </div>

      <form class="flex items-center gap-2" onsubmit={(e) => void saveKey(e)}>
        <input
          type="password"
          class="field h-8 flex-1 text-xs"
          placeholder={keyPresent === true ? "Enter a new key to replace the saved one" : "Paste your TypeSafe API key"}
          aria-label="TypeSafe API key"
          autocomplete="off"
          spellcheck="false"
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
          {keyBusy === "save" ? "Saving…" : "Save key"}
        </button>
      </form>

      {#if keyStatus}
        <p class="text-xs text-ok" role="status" data-testid="fast-decisions-key-status">{keyStatus}</p>
      {/if}
      {#if keyError}
        <p class="text-xs text-danger" role="alert" data-testid="fast-decisions-key-error">{keyError}</p>
      {/if}
    </section>
  {:else if activeTab === "points"}
    {#if !settings.consent}
      <div class="rounded-card border border-line bg-surface-2 px-3.5 py-2.5 text-xs text-muted" data-testid="fast-decisions-consent-gate-notice">
        Accept consent in
        <button type="button" class="font-medium text-accent underline underline-offset-2" onclick={() => (activeTab = "setup")}>
          Setup & consent
        </button>
        before turning on any decision point.
      </div>
    {:else if keyPresent === false}
      <div class="rounded-card border border-line bg-surface-2 px-3.5 py-2.5 text-xs text-muted" data-testid="fast-decisions-missing-key-notice">
        No TypeSafe key is saved yet. Your choices below are stored, and nothing will contact TypeSafe until you add a key in
        <button type="button" class="font-medium text-accent underline underline-offset-2" onclick={() => (activeTab = "setup")}>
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
                label={point.label}
                hint={point.description}
                checked={enabled}
                disabled={!settings.consent || busy}
                onchange={(v) => togglePoint(point.id, v)}
              />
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
                onchange={(e) => changePointMode(point.id, e.currentTarget.value)}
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
                      <button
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
                <input
                  type="text"
                  class="field !h-7 text-2xs"
                  placeholder="Role (e.g. coder)"
                  aria-label="Role name"
                  bind:value={pairRole}
                  disabled={!settings.consent || busy}
                  data-testid="fast-decision-p3-role-input"
                />
                <input
                  type="text"
                  class="field !h-7 text-2xs"
                  placeholder="Small model"
                  aria-label="Small model"
                  bind:value={pairSmall}
                  disabled={!settings.consent || busy}
                  data-testid="fast-decision-p3-small-input"
                />
                <input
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
