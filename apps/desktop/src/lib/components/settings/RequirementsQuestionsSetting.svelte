<!--
  Settings → Automation → Autonomy: requirements questions level (`orc.resolve.ambiguity`).
  Ships at Always ask (101) with a hard floor of 100 (`min_level = 100`), so Settings offers
  ONLY "Always ask" or "Full Auto (100) only" — never below 100.
-->
<script lang="ts">
  import {
    ALWAYS_ASK_LEVEL,
    ALWAYS_ASK_WARNING_ACK,
    FULL_AUTO_LEVEL,
    RESOLVE_AMBIGUITY_ACTION_ID,
    actionLevelChoices,
    effectiveActionLevel,
  } from "../../policy/action-overrides";
  import { daemon } from "../../stores/daemon.svelte";

  const ACTION_SPEC = { shippedLevel: ALWAYS_ASK_LEVEL, minLevel: FULL_AUTO_LEVEL, locked: false } as const;
  const choices = actionLevelChoices(ACTION_SPEC);

  const currentLevel = $derived(
    effectiveActionLevel(daemon.actionOverrides[RESOLVE_AMBIGUITY_ACTION_ID]?.level, ACTION_SPEC),
  );

  let pendingConfirm = $state(false);
  let busy = $state(false);
  let error = $state<string | null>(null);

  async function onSelectChange(event: Event): Promise<void> {
    const next = Number((event.currentTarget as HTMLSelectElement).value);
    error = null;
    if (next === FULL_AUTO_LEVEL && currentLevel >= ALWAYS_ASK_LEVEL) {
      pendingConfirm = true;
      return;
    }
    pendingConfirm = false;
    await save(next >= ALWAYS_ASK_LEVEL ? null : next);
  }

  async function confirmFullAuto(): Promise<void> {
    pendingConfirm = false;
    await save(FULL_AUTO_LEVEL, ALWAYS_ASK_WARNING_ACK);
  }

  function cancelConfirm(): void {
    pendingConfirm = false;
    error = null;
  }

  async function save(level: number | null, acknowledged?: string): Promise<void> {
    busy = true;
    error = null;
    try {
      await daemon.setActionOverride(RESOLVE_AMBIGUITY_ACTION_ID, level, acknowledged);
    } catch (err) {
      error = err instanceof Error ? err.message : String(err);
    } finally {
      busy = false;
    }
  }
</script>

<section
  class="card flex flex-col gap-3 p-4"
  aria-labelledby="requirements-questions-title"
  data-testid="settings-requirements-questions"
>
  <div class="flex flex-wrap items-center justify-between gap-x-6 gap-y-3">
    <div class="min-w-0 flex-1 basis-64">
      <h3 id="requirements-questions-title" class="text-[13px] font-medium">Requirements questions</h3>
      <p class="mt-0.5 text-xs leading-relaxed text-muted">
        Tamma always asks you to answer open product questions in requirements. You can allow it only at Full Auto (100), never below 100.
      </p>
    </div>
    <select
      class="field !h-8 w-auto min-w-[11rem] text-xs"
      aria-label="Requirements questions level"
      data-testid="requirements-questions-level"
      value={String(pendingConfirm ? FULL_AUTO_LEVEL : currentLevel)}
      disabled={busy}
      onchange={onSelectChange}
    >
      {#each choices as choice (choice.value)}
        <option value={String(choice.value)}>{choice.label}</option>
      {/each}
    </select>
  </div>

  {#if pendingConfirm}
    <div
      class="flex flex-wrap items-center justify-between gap-3 rounded-md border border-warn/40 bg-warn/10 px-3 py-2 text-xs"
      role="alert"
      data-testid="requirements-questions-confirm"
    >
      <p class="min-w-0 flex-1 text-fg">
        This action normally always asks. When your automation level is 100, Tamma will answer open requirements questions on your behalf.
      </p>
      <div class="flex shrink-0 items-center gap-2">
        <button type="button" class="btn btn-sm" onclick={cancelConfirm} data-testid="requirements-questions-cancel">Cancel</button>
        <button type="button" class="btn btn-primary btn-sm" onclick={confirmFullAuto} data-testid="requirements-questions-allow">Allow at 100</button>
      </div>
    </div>
  {/if}

  {#if error}
    <p class="text-xs text-danger" role="alert" data-testid="requirements-questions-error">{error}</p>
  {/if}
</section>
