<!--
  The automation tutorial (action levels v2, §13). Twelve screens, one at a time. Each screen
  has its own action (Continue, a tick, the practice slider, a practice approve and decline,
  opening and closing a practice warning, or choosing a level), and Continue stays disabled
  until it is done. There is no skip and no "accept all". Leaving the view is not skipping:
  automation simply stays off until the last screen is confirmed.

  The lists come from the action matrix (`tutorial/model.ts`, `loadTutorialMatrix`). After
  finishing, the same screens open again read-only for review.
-->
<script lang="ts">
  import { tick as nextTick } from "svelte";
  import { Dialog } from "bits-ui";
  import { i18n } from "../../i18n/i18n.svelte";
  import type { MessageKey } from "../../i18n/catalog.en";
  import { ui } from "../../stores/ui.svelte";
  import { tutorial as defaultTutorial } from "../../stores/tutorial.svelte";
  import type { AutomationTutorial } from "../../tutorial/tutorial.svelte";
  import { alwaysAsk, EXAMPLE_IDS, listed, OVERRIDE_SAMPLE_ID, plainAbout, partition, presetAdds, presets, SCREENS, SLIDER_IDS, type ListedAction, type TickScreen } from "../../tutorial/model";
  import Icon from "../primitives/Icon.svelte";

  let { tutorial = defaultTutorial }: { tutorial?: AutomationTutorial } = $props();

  const t = (key: MessageKey, params?: Record<string, string | number>) => i18n.t(key, params);
  const name = (row: ListedAction) => i18n.t(`tutorial.action.${row.id}`);

  const matrix = $derived(tutorial.matrix);
  const screen = $derived(tutorial.screen);
  const review = $derived(tutorial.mode === "review");
  const action = $derived(SCREENS.find((s) => s.n === screen)?.action ?? "continue");
  const defaultLevel = $derived(matrix?.dial.default ?? 75);

  // Screen 4: a practice level only. It never changes the real one.
  let practiceLevel = $state(0);
  let overrideOpen = $state(false);
  let practiceAnswers = $state<Record<string, "approved" | "declined">>({});

  let heading = $state<HTMLHeadingElement | null>(null);
  $effect(() => {
    // Move focus to the new screen's heading so keyboard and screen-reader users start there.
    void screen;
    void tutorial.finishedNow;
    void nextTick().then(() => heading?.focus());
  });

  $effect(() => {
    void tutorial.loadMatrix();
  });

  const hintKey = $derived<MessageKey | null>(
    tutorial.canAdvance ? null
      : action === "tick" ? "tutorial.hint.tick"
      : action === "slider" ? "tutorial.hint.slider"
      : action === "practice" ? "tutorial.hint.practice"
      : action === "override" ? "tutorial.hint.override"
      : null,
  );

  const reviewLevel = $derived(tutorial.status?.level ?? defaultLevel);
  const chosenLevel = $derived(review ? reviewLevel : tutorial.progress.level);

  function onPractice(id: string, answer: "approved" | "declined"): void {
    practiceAnswers = { ...practiceAnswers, [id]: answer };
    const values = Object.values(practiceAnswers);
    if (values.includes("approved")) tutorial.answerPractice("approved");
    if (values.includes("declined")) tutorial.answerPractice("declined");
  }

  function onOverrideOpenChange(open: boolean): void {
    overrideOpen = open;
    // Every way of closing (the button, Esc, the overlay) closes without saving.
    if (!open) tutorial.overrideClosed();
  }

  function onTick(screenN: TickScreen, e: Event): void {
    tutorial.tick(screenN, (e.currentTarget as HTMLInputElement).checked);
  }

  function ticked(screenN: TickScreen): boolean {
    return review || tutorial.progress.ticks[screenN] !== undefined;
  }

  async function turnOn(): Promise<void> {
    await tutorial.finish();
  }

  const PRACTICE = [
    { id: "push", key: "tutorial.s7.sample.push" as const, level: "git.push" },
    { id: "command", key: "tutorial.s7.sample.command" as const, level: "shell.run" },
  ];
  const levelOf = (id: string) => matrix?.actions.find((a) => a.id === id)?.level;
</script>

{#snippet levelBadge(level: number)}
  {#if matrix && level >= matrix.dial.never}
    <span class="chip !h-5 shrink-0 text-2xs"><Icon name="lock" size={11} />{t("tutorial.alwaysAsks")}</span>
  {:else}
    <span class="chip !h-5 shrink-0 font-mono text-2xs tabular-nums" aria-label={t("tutorial.level", { level })}>{level}</span>
  {/if}
{/snippet}

{#snippet twoLists(level: number, runsKey: MessageKey, asksKey: MessageKey, testid: string)}
  {#if matrix}
    {@const lists = partition(matrix, level)}
    <div class="grid gap-3 sm:grid-cols-2" data-testid={testid} data-level={level}>
      <section class="rounded-lg border border-line p-3" aria-labelledby="{testid}-runs">
        <h3 id="{testid}-runs" class="mb-2 flex items-center gap-1.5 text-xs font-semibold"><Icon name="checkCircle" size={13} class="text-ok" />{t(runsKey, { level })}</h3>
        <ul class="flex flex-col gap-1 text-xs" data-testid="{testid}-runs-list">
          {#each lists.runs as row (row.id)}
            <li class="flex items-center gap-2" data-action={row.id}><span class="min-w-0 flex-1">{name(row)}</span>{@render levelBadge(row.level)}</li>
          {:else}
            <li class="text-muted">{t("tutorial.none")}</li>
          {/each}
        </ul>
      </section>
      <section class="rounded-lg border border-line p-3" aria-labelledby="{testid}-asks">
        <h3 id="{testid}-asks" class="mb-2 flex items-center gap-1.5 text-xs font-semibold"><Icon name="inbox" size={13} class="text-warn" />{t(asksKey, { level })}</h3>
        <ul class="flex flex-col gap-1 text-xs" data-testid="{testid}-asks-list">
          {#each lists.asks as row (row.id)}
            <li class="flex items-center gap-2" data-action={row.id}><span class="min-w-0 flex-1">{name(row)}</span>{@render levelBadge(row.level)}</li>
          {:else}
            <li class="text-muted">{t("tutorial.none")}</li>
          {/each}
        </ul>
      </section>
    </div>
  {/if}
{/snippet}

{#snippet tickBox(screenN: TickScreen, key: MessageKey)}
  <label class="flex cursor-pointer items-start gap-2.5 rounded-lg border border-line bg-surface-2 p-3 text-[13px] font-medium has-[:checked]:border-accent" data-testid="tutorial-tick-{screenN}">
    <input type="checkbox" class="mt-0.5 size-4 shrink-0 accent-[var(--color-accent)]" checked={ticked(screenN)} disabled={review} onchange={(e) => onTick(screenN, e)} />
    <span>{t(key)}</span>
  </label>
{/snippet}

<div class="mx-auto flex max-w-2xl flex-col gap-4 p-5" data-testid="automation-tutorial" data-mode={tutorial.mode} data-screen={screen}>
  {#if tutorial.mode === "review"}
    <p class="flex items-start gap-2 rounded-lg bg-surface-2 px-3 py-2 text-xs text-muted" data-testid="tutorial-review-note"><Icon name="book" size={13} class="mt-px shrink-0" />{t("tutorial.reviewNote")}</p>
  {:else if tutorial.mode === "update"}
    <p class="flex items-start gap-2 rounded-lg border border-warn/40 bg-warn/10 px-3 py-2 text-xs" data-testid="tutorial-update-note"><Icon name="info" size={13} class="mt-px shrink-0 text-warn" />{t("tutorial.updateNote")}</p>
  {/if}

  {#if tutorial.finishedNow}
    <section class="card flex flex-col gap-3 p-5" data-testid="tutorial-done" aria-labelledby="tutorial-heading">
      <h2 id="tutorial-heading" tabindex="-1" bind:this={heading} class="flex items-center gap-2 text-base font-semibold outline-none"><Icon name="checkCircle" size={18} class="text-ok" />{t("tutorial.done.title", { level: tutorial.status?.level ?? chosenLevel })}</h2>
      <p class="text-[13px] leading-relaxed">{t("tutorial.done.body", { level: tutorial.status?.level ?? chosenLevel })}</p>
      <p class="text-xs text-muted">{t(tutorial.status?.savedTo === "account" ? "tutorial.done.saved.account" : "tutorial.done.saved.this_computer")}</p>
      <button type="button" class="btn btn-primary self-start" onclick={() => ui.closeView()}>{t("tutorial.done.back")}</button>
    </section>
  {:else}
    <div class="flex flex-col gap-2">
      <p class="text-xs text-muted" data-testid="tutorial-step">{t("tutorial.stepOf", { n: tutorial.index + 1, total: tutorial.screens.length })}</p>
      <ol class="flex gap-1" aria-label={t("tutorial.steps")}>
        {#each tutorial.screens as n, i (n)}
          <li class="h-1 flex-1 rounded-full {i <= tutorial.index ? 'bg-accent' : 'bg-raised'}" aria-current={i === tutorial.index ? "step" : undefined}><span class="sr-only">{t("tutorial.stepOf", { n: i + 1, total: tutorial.screens.length })}</span></li>
        {/each}
      </ol>
    </div>

    <section class="card flex flex-col gap-3 p-5" aria-labelledby="tutorial-heading" data-testid="tutorial-screen">
      <h2 id="tutorial-heading" tabindex="-1" bind:this={heading} class="text-base font-semibold outline-none">
        {#if screen === 5}{t("tutorial.s5.title", { level: defaultLevel })}{:else}{t(`tutorial.s${screen}.title` as MessageKey)}{/if}
      </h2>

      {#if !matrix && [3, 4, 5, 6, 8, 11, 12].includes(screen)}
        {#if tutorial.matrixError}
          <p class="text-xs text-danger" role="alert">{t("tutorial.loadError", { reason: tutorial.matrixError })}</p>
          <button type="button" class="btn btn-sm self-start" onclick={() => void tutorial.loadMatrix()}>{t("tutorial.retry")}</button>
        {:else}
          <p class="text-xs text-muted" role="status">{t("tutorial.loading")}</p>
        {/if}
      {:else if screen === 1}
        <p class="text-[13px] leading-relaxed">{t("tutorial.s1.body")}</p>
        <p class="text-[13px] leading-relaxed text-muted">{t("tutorial.s1.paused")}</p>
      {:else if screen === 2}
        <p class="text-[13px]">{t("tutorial.s2.intro")}</p>
        <ul class="ms-5 list-disc text-[13px] leading-relaxed">
          <li>{t("tutorial.s2.misread")}</li>
          <li>{t("tutorial.s2.break")}</li>
          <li>{t("tutorial.s2.delete")}</li>
          <li>{t("tutorial.s2.hidden")}</li>
        </ul>
        <p class="text-[13px] leading-relaxed">{t("tutorial.s2.risk")}</p>
        {@render tickBox(2, "tutorial.s2.tick")}
      {:else if screen === 3 && matrix}
        <p class="text-[13px] leading-relaxed">{t("tutorial.s3.body")}</p>
        <h3 class="eyebrow">{t("tutorial.s3.examples")}</h3>
        <ul class="flex flex-col gap-1.5" data-testid="tutorial-examples">
          {#each listed(matrix, EXAMPLE_IDS) as row (row.id)}
            <li class="flex items-center gap-3 text-[13px]" data-action={row.id}>
              <span class="w-8 text-end font-mono font-semibold tabular-nums">{row.level}</span>
              <span class="relative h-1.5 w-24 shrink-0 overflow-hidden rounded-full bg-raised" aria-hidden="true"><span class="absolute inset-y-0 start-0 bg-accent" style:width="{Math.min(row.level, 100)}%"></span></span>
              <span>{name(row)}</span>
            </li>
          {/each}
        </ul>
      {:else if screen === 4 && matrix}
        <p class="text-[13px] leading-relaxed">{t("tutorial.s4.body")}</p>
        <p class="text-xs text-muted">{t("tutorial.s4.try")}</p>
        <div class="flex items-center gap-3">
          <input
            type="range"
            class="min-w-0 flex-1 accent-[var(--color-accent)]"
            min={matrix.dial.min}
            max={matrix.dial.max}
            step="1"
            bind:value={practiceLevel}
            oninput={() => tutorial.moveSlider()}
            aria-label={t("tutorial.s4.slider")}
            aria-valuetext={t("tutorial.s4.valuetext", { value: practiceLevel })}
            data-testid="tutorial-slider"
          />
          <span class="w-10 text-end font-mono text-lg font-semibold tabular-nums" aria-hidden="true">{practiceLevel}</span>
        </div>
        <ul class="flex flex-col gap-1" aria-live="polite" data-testid="tutorial-slider-list">
          {#each listed(matrix, SLIDER_IDS) as row (row.id)}
            {@const runs = row.level < matrix.dial.never && row.level <= practiceLevel}
            <li class="flex items-center gap-2 text-xs" data-action={row.id} data-runs={runs}>
              <span class="w-8 text-end font-mono tabular-nums text-muted">{row.level >= matrix.dial.never ? "—" : row.level}</span>
              <span class="min-w-0 flex-1">{name(row)}</span>
              <span class="chip !h-5 text-2xs {runs ? 'text-ok' : 'text-warn'}"><Icon name={runs ? "checkCircle" : "inbox"} size={11} />{runs ? t("tutorial.runs") : t("tutorial.asks")}</span>
            </li>
          {/each}
        </ul>
        <p class="text-2xs text-faint">{t("tutorial.s4.practiceNote")}</p>
      {:else if screen === 5 && matrix}
        {@render twoLists(defaultLevel, "tutorial.s5.runs", "tutorial.s5.asks", "tutorial-default-lists")}
        <p class="text-xs text-muted">{t("tutorial.s5.toolchain")}</p>
        <p class="flex items-start gap-2 rounded-lg border border-warn/40 bg-warn/10 px-3 py-2 text-[13px]" data-testid="tutorial-seen"><Icon name="alert" size={14} class="mt-0.5 shrink-0 text-warn" />{t("tutorial.s5.seen", { level: defaultLevel })}</p>
        {@render tickBox(5, "tutorial.s5.tick")}
      {:else if screen === 6 && matrix}
        {@const all = alwaysAsk(matrix)}
        <p class="text-[13px] leading-relaxed">{t("tutorial.s6.body")}</p>
        <p class="text-[13px] leading-relaxed">{t("tutorial.s6.locked")}</p>
        <ul class="flex flex-col gap-1 text-xs" data-testid="tutorial-locked">
          {#each all.filter((a) => a.locked) as a (a.id)}
            <li class="flex items-start gap-2"><Icon name="lock" size={12} class="mt-0.5 shrink-0 text-faint" /><span class="min-w-0 flex-1">{plainAbout(a.about)}</span><span class="sr-only">{t("tutorial.s6.lockedLabel")}</span></li>
          {/each}
        </ul>
        <details class="text-xs" data-testid="tutorial-always-ask">
          <summary class="cursor-pointer text-muted select-none">{t("tutorial.s6.all", { count: all.length })}</summary>
          <ul class="mt-2 flex flex-col gap-1">
            {#each all as a (a.id)}
              <li class="flex items-start gap-2" data-action={a.id}><Icon name={a.locked ? "lock" : "inbox"} size={12} class="mt-0.5 shrink-0 text-faint" /><span>{plainAbout(a.about)}</span></li>
            {/each}
          </ul>
        </details>
      {:else if screen === 7}
        <p class="text-[13px] leading-relaxed">{t("tutorial.s7.where")}</p>
        <ul class="ms-5 list-disc text-[13px] leading-relaxed">
          <li>{t("tutorial.s7.once")}</li>
          <li>{t("tutorial.s7.scheduled")}</li>
          <li>{t("tutorial.s7.mcp")}</li>
        </ul>
        <p class="text-xs text-muted">{t("tutorial.s7.try")}</p>
        <ul class="flex flex-col gap-2" data-testid="tutorial-practice">
          {#each PRACTICE as sample (sample.id)}
            {@const answer = practiceAnswers[sample.id]}
            {@const level = levelOf(sample.level)}
            <li class="rounded-lg border border-line p-3" data-testid="practice-{sample.id}" data-answer={answer ?? ""}>
              <div class="flex items-center gap-2">
                <span class="chip !h-5 text-2xs text-muted">{t("tutorial.s7.practice")}</span>
                {#if level !== undefined}{@render levelBadge(level)}{/if}
              </div>
              <p class="mt-1.5 text-[13px] font-medium" id="practice-{sample.id}-label">{t(sample.key)}</p>
              <div class="mt-2 flex gap-2" role="group" aria-labelledby="practice-{sample.id}-label">
                <button type="button" class="btn btn-sm" aria-pressed={answer === "approved"} onclick={() => onPractice(sample.id, "approved")}><Icon name="check" size={13} />{t("tutorial.s7.approve")}</button>
                <button type="button" class="btn btn-sm btn-ghost" aria-pressed={answer === "declined"} onclick={() => onPractice(sample.id, "declined")}><Icon name="x" size={13} />{t("tutorial.s7.decline")}</button>
              </div>
              {#if answer}<p class="mt-1.5 text-xs text-muted" role="status">{t(answer === "approved" ? "tutorial.s7.approved" : "tutorial.s7.declined")}</p>{/if}
            </li>
          {/each}
        </ul>
      {:else if screen === 8 && matrix}
        {@const sample = listed(matrix, [OVERRIDE_SAMPLE_ID])[0]}
        <p class="text-[13px] leading-relaxed">{t("tutorial.s8.body")}</p>
        <p class="text-xs text-muted">{t("tutorial.s8.try")}</p>
        {#if sample}
          <div class="flex items-center gap-2 rounded-lg border border-line p-3 text-[13px]">
            <span class="min-w-0 flex-1 font-medium">{name(sample)}</span>
            {@render levelBadge(sample.level)}
            <button type="button" class="btn btn-sm" data-testid="tutorial-override-open" onclick={() => onOverrideOpenChange(true)}>{t("tutorial.s8.open")}</button>
          </div>
        {/if}
        {#if tutorial.progress.overrideSeen && !review}<p class="text-xs text-muted" role="status">{t("tutorial.s8.closed")}</p>{/if}
      {:else if screen === 9}
        <p class="text-[13px] leading-relaxed">{t("tutorial.s9.sandbox")}</p>
        <p class="text-[13px] leading-relaxed">{t("tutorial.s9.more")}</p>
        <p class="text-[13px] leading-relaxed font-medium">{t("tutorial.s9.review")}</p>
      {:else if screen === 10}
        <p class="text-[13px] leading-relaxed">{t("tutorial.s10.body")}</p>
        <p class="text-xs text-muted">{t("tutorial.s10.later")}</p>
      {:else if screen === 11 && matrix}
        <p class="text-[13px] leading-relaxed">{t("tutorial.s11.body", { level: defaultLevel })}</p>
        <fieldset class="flex flex-col gap-2" data-testid="tutorial-presets">
          <legend class="sr-only">{t("tutorial.s11.group")}</legend>
          {#each presets(matrix) as p (p)}
            {@const adds = presetAdds(matrix, p)}
            <label class="flex cursor-pointer items-start gap-3 rounded-lg border border-line p-3 has-[:checked]:border-accent has-[:checked]:bg-surface-2" data-testid="preset-{p}">
              <input type="radio" name="tutorial-level" class="mt-1 shrink-0 accent-[var(--color-accent)]" value={p} checked={chosenLevel === p} disabled={review} onchange={() => tutorial.choose(p)} />
              <span class="flex min-w-0 flex-col gap-0.5">
                <span class="flex items-center gap-2 text-[13px] font-semibold"><span class="font-mono tabular-nums">{p}</span>
                  {#if p === defaultLevel}<span class="chip !h-5 text-2xs">{t("tutorial.s11.default")}</span>{/if}
                  {#if review && p === reviewLevel}<span class="chip !h-5 text-2xs text-accent">{t("tutorial.s11.current")}</span>{/if}
                </span>
                <span class="text-xs text-muted">{p === matrix.dial.min ? t("tutorial.s11.nothing") : t("tutorial.s11.adds", { list: adds.length ? adds.map(name).join(", ") : t("tutorial.none") })}</span>
              </span>
            </label>
          {/each}
        </fieldset>
      {:else if screen === 12 && matrix}
        <p class="text-[13px] font-medium" data-testid="tutorial-chosen">{review ? t("tutorial.review.on", { level: chosenLevel }) : t("tutorial.s12.chosen", { level: chosenLevel })}</p>
        {@render twoLists(chosenLevel, "tutorial.s12.runs", "tutorial.s12.asks", "tutorial-summary")}
        <p class="text-xs text-muted">{t("tutorial.s12.always", { count: alwaysAsk(matrix).length })}</p>
        {#if !review}{@render tickBox(12, "tutorial.s12.tick")}{/if}
        <p class="text-2xs text-faint">{t("tutorial.s12.change")}</p>
      {/if}

      {#if tutorial.error}<p class="text-xs text-danger" role="alert">{tutorial.error}</p>{/if}

      <div class="mt-2 flex flex-wrap items-center gap-2 border-t border-line pt-3">
        {#if tutorial.index > 0}
          <button type="button" class="btn btn-sm btn-ghost" data-testid="tutorial-back" onclick={() => tutorial.back()}><Icon name="arrowLeft" size={13} class="rtl:-scale-x-100" />{t("tutorial.back")}</button>
        {/if}
        <span class="min-w-0 flex-1 text-end text-xs text-muted" id="tutorial-hint" aria-live="polite">{#if hintKey}{t(hintKey)}{/if}</span>
        {#if tutorial.isLast && !review}
          <button type="button" class="btn btn-primary" data-testid="tutorial-turn-on" disabled={!tutorial.canAdvance || tutorial.busy || !matrix} aria-describedby={hintKey ? "tutorial-hint" : undefined} onclick={() => void turnOn()}>
            {tutorial.busy ? t("tutorial.s12.turningOn") : t("tutorial.s12.turnOn")}
          </button>
        {:else if !tutorial.isLast}
          <button type="button" class="btn btn-primary" data-testid="tutorial-continue" disabled={!tutorial.canAdvance || (!matrix && [3, 4, 5, 6, 8, 11].includes(screen))} aria-describedby={hintKey ? "tutorial-hint" : undefined} onclick={() => tutorial.next()}>
            {review ? t("tutorial.next") : t("tutorial.continue")}<Icon name="arrowRight" size={13} class="rtl:-scale-x-100" />
          </button>
        {/if}
      </div>
    </section>
  {/if}
</div>

<Dialog.Root open={overrideOpen} onOpenChange={onOverrideOpenChange}>
  <Dialog.Portal>
    <Dialog.Overlay class="fixed inset-0 z-40 bg-scrim" />
    <Dialog.Content class="dialog-surface fixed top-1/4 left-1/2 z-50 w-[480px] max-w-[90vw] -translate-x-1/2 p-6 text-fg" data-testid="tutorial-override-dialog">
      <Dialog.Title class="flex items-center gap-2 text-base font-semibold"><Icon name="alert" size={16} class="text-warn" />{t("tutorial.s8.dialogTitle")}</Dialog.Title>
      <Dialog.Description class="mt-3 text-[13px] leading-relaxed">{t("tutorial.s8.warning")}</Dialog.Description>
      <label class="mt-4 flex items-center gap-2 text-xs text-muted">
        {t("tutorial.s8.newLevel")}
        <input class="field !h-7 !w-16 font-mono" value="95" disabled />
      </label>
      <p class="mt-2 text-xs text-muted">{t("tutorial.s8.practiceOnly")}</p>
      <div class="mt-6 flex flex-wrap justify-end gap-2">
        <button type="button" class="btn" disabled>{t("tutorial.s8.save")}</button>
        <Dialog.Close class="btn btn-primary" data-testid="tutorial-override-close">{t("tutorial.s8.close")}</Dialog.Close>
      </div>
    </Dialog.Content>
  </Dialog.Portal>
</Dialog.Root>
