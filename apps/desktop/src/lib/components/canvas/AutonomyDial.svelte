<!--
  Autonomy Dial (D6-2), the status bar's permanent trust control. One click or
  ⌘L opens the popover; it closes with snap and returns focus to the trigger.
  The shown value is ALWAYS the daemon's committed value (a drag only previews,
  and a pending write is labelled as such). Tick marks and the effect summary
  are two renderings of one action-catalog read model (`lib/policy/dial.ts`),
  so the floor can never be visually lied about. Running workflows re-read
  policy at their next gate; the popover says so instead of pretending.
-->
<script lang="ts">
  import { plainText } from "../../text-entry";
  import { Popover, Slider } from "bits-ui";
  import { announcer } from "../../a11y/announcer.svelte";
  import { i18n } from "../../i18n/i18n.svelte";
  import { AUTONOMY_MAX, AUTONOMY_MIN } from "../../ipc/types";
  import { affectedWorkflows, clampDial, effectSummary, latestChanges, nextUnlock, shortList, stepDial, ticksFor } from "../../policy/dial";
  import { daemon } from "../../stores/daemon.svelte";
  import { tutorial } from "../../stores/tutorial.svelte";
  import { ui } from "../../stores/ui.svelte";
  import Icon from "../primitives/Icon.svelte";

  // Mounted in the status bar (quick control) and in Settings → Automation → Autonomy.
  // Both read and write the same committed value; only the popover's open flag differs.
  let { surface = "status-bar" }: { surface?: "status-bar" | "settings" } = $props();
  let settingsOpen = $state(false);

  let draft = $state<number | null>(null);
  let pending = $state<number | null>(null);
  let typed = $state("");
  let error = $state<string | null>(null);
  let showHistory = $state(false);

  const committed = $derived(daemon.state.autonomy);
  const shown = $derived(draft ?? committed);
  const catalog = $derived(daemon.state.actionCatalog);
  const ticks = $derived(ticksFor(catalog, shown));
  const brief = (labels: readonly string[]): string => {
    const { list, more } = shortList(labels);
    return more ? i18n.t("dial.andMore", { list, count: more }) : list;
  };
  const summary = $derived(effectSummary(catalog, shown));
  const next = $derived(nextUnlock(catalog, shown));
  const running = $derived(affectedWorkflows(daemon.state.projects));
  const history = $derived(latestChanges(daemon.state.policyHistory, 12));

  $effect(() => {
    // Keep the typed field in step with the committed value when not editing.
    if (draft === null) typed = String(committed);
  });

  async function commit(value: number): Promise<void> {
    const v = clampDial(value);
    error = null;
    if (v === committed) {
      draft = null;
      return;
    }
    pending = v;
    try {
      await daemon.setAutonomy(v, surface);
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
      announcer.announce("error", { message: error });
    } finally {
      pending = null;
      draft = null;
    }
  }

  function onSliderKey(e: KeyboardEvent): void {
    // Shift+Arrow steps by 5 (bits-ui handles plain arrows ±1).
    if (!e.shiftKey) return;
    const v = stepDial(shown, e.key, true);
    if (v === null) return;
    e.preventDefault();
    e.stopPropagation();
    void commit(v);
  }

  function onTyped(e: SubmitEvent): void {
    e.preventDefault();
    const v = Number.parseInt(typed, 10);
    if (!Number.isFinite(v) || v < AUTONOMY_MIN || v > AUTONOMY_MAX) {
      error = i18n.t("dial.rangeError", { min: AUTONOMY_MIN, max: AUTONOMY_MAX });
      return;
    }
    void commit(v);
  }

  function surfaceLabel(s: string): string {
    switch (s) {
      case "status-bar":
        return i18n.t("dial.surface.statusBar");
      case "welcome":
        return i18n.t("dial.surface.welcome");
      case "settings":
        return i18n.t("dial.surface.settings");
      default:
        return i18n.t("dial.surface.desktop");
    }
  }
</script>

<Popover.Root bind:open={() => (surface === "settings" ? settingsOpen : ui.dialOpen), (v) => (surface === "settings" ? (settingsOpen = v) : (ui.dialOpen = v))}>
  <Popover.Trigger
    class="flex h-6 items-center gap-1.5 rounded-control px-2 text-xs transition-colors hover:bg-hover data-[state=open]:bg-active"
    aria-label={i18n.t("dial.trigger", { value: committed })}
    title={i18n.t("dial.help")}
    data-testid={surface === "settings" ? "settings-dial-trigger" : "dial-trigger"}
  >
    <Icon name="sliders" size={13} class="text-muted" />
    <span class="text-muted">{i18n.t("dial.short")}</span>
    <span class="font-mono font-semibold tabular-nums">{daemon.policyReadError ? "—" : committed}</span>
    <span class="relative h-1 w-10 overflow-hidden rounded-full bg-meter" aria-hidden="true">
      <span class="absolute inset-y-0 start-0 bg-fg" style:width="{((committed - AUTONOMY_MIN) / (AUTONOMY_MAX - AUTONOMY_MIN)) * 100}%"></span>
    </span>
    {#if pending !== null}<span class="text-2xs text-warn">{i18n.t("dial.pending")}</span>{/if}
  </Popover.Trigger>
  <Popover.Portal>
    <Popover.Content side={surface === "settings" ? "bottom" : "top"} sideOffset={8} align="start" class="z-50 w-[22rem] pop-surface p-4 text-xs" data-testid={surface === "settings" ? "settings-dial-popover" : "dial-popover"}>
      <div class="flex items-baseline justify-between">
        <span class="text-sm font-semibold">{i18n.t("dial.title")}</span>
        <span class="font-mono text-2xl font-semibold tabular-nums">{shown}</span>
      </div>
      <p class="mt-1 mb-3 text-xs leading-relaxed text-muted" data-testid="dial-help">{i18n.t("dial.explanation")}</p>
      {#if tutorial.paused}
        <p class="mb-3 flex items-start gap-1.5 rounded-lg border border-warn/40 bg-warn/10 px-2.5 py-2" data-testid="dial-tutorial-paused">
          <Icon name="shield" size={13} class="mt-px shrink-0 text-warn" />
          <span class="min-w-0 flex-1">{i18n.t("tutorial.dial.paused")}</span>
          <button data-testid="dial-open-tutorial" type="button" class="btn btn-sm" onclick={() => { ui.dialOpen = false; settingsOpen = false; tutorial.open(); }}>{i18n.t("tutorial.banner.start")}</button>
        </p>
      {/if}
      <Slider.Root
        type="single"
        min={AUTONOMY_MIN}
        max={AUTONOMY_MAX}
        step={1}
        value={shown}
        onValueChange={(v) => (draft = v)}
        onValueCommit={(v) => void commit(v)}
        onkeydowncapture={onSliderKey}
        class="relative flex h-6 w-full touch-none items-center select-none"
      >
        <span class="relative h-1.5 w-full grow rounded-full bg-raised">
          <Slider.Range class="absolute h-full rounded-full bg-accent" />
        </span>
        {#each ticks as tk (tk.at)}
          <span class="pointer-events-none absolute top-1/2 h-3 w-0.5 -translate-y-1/2 rounded {tk.reached ? 'bg-accent-2' : 'bg-border'}" style:inset-inline-start="{tk.pos}%" data-testid="dial-tick" data-at={tk.at}></span>
        {/each}
        <Slider.Thumb index={0} aria-label={i18n.t("dial.slider")} aria-valuetext={i18n.t("dial.valuetext", { value: shown })} class="block size-4.5 rounded-full border-2 border-accent bg-bg shadow" />
      </Slider.Root>
      <div class="mt-1.5 flex justify-between text-2xs text-muted"><span>{i18n.t("dial.min")}</span><span>{i18n.t("dial.max")}</span></div>

      <form class="mt-2 flex items-center gap-2" onsubmit={onTyped}>
        <label class="text-2xs text-muted" for="dial-typed">{i18n.t("dial.typed")}</label>
        <input {...plainText} data-testid="dial-typed" id="dial-typed" class="field !h-7 !w-16 font-mono" inputmode="numeric" bind:value={typed} onfocus={() => (draft = draft ?? committed)} onblur={() => (draft = null)} />
        <button data-testid="dial-typed-apply" type="submit" class="btn btn-sm">{i18n.t("dial.set")}</button>
      </form>

      {#if summary.unavailable}
        <p class="mt-3 rounded-lg bg-surface-2 px-2.5 py-2 text-muted" data-testid="dial-catalog-unavailable">{i18n.t("dial.catalogUnavailable")}</p>
      {:else}
        <p class="mt-3 rounded-lg bg-surface-2 px-2.5 py-2" data-testid="dial-effect">
          <span class="text-muted">{i18n.t("dial.at", { value: shown })}</span>
          {summary.auto.length ? i18n.t("dial.autoList", { list: brief(summary.auto) }) : i18n.t("dial.everyGate")}
          {#if summary.escalate.length}<span class="text-muted"> — {i18n.t("dial.escalateList", { list: brief(summary.escalate) })}</span>{/if}
        </p>
        <ul class="mt-2 flex max-h-48 flex-col gap-1 overflow-y-auto" aria-label={i18n.t("dial.ticksLabel")}>
          {#each ticks as tk (tk.at)}
            <li class="flex items-center gap-2">
              <span class="w-7 shrink-0 font-mono tabular-nums text-muted">{tk.at}</span>
              <Icon name={tk.reached ? "checkCircle" : "circleDashed"} size={12} class="shrink-0 {tk.reached ? 'text-ok' : 'text-faint'}" />
              <span class="min-w-0 flex-1 truncate">{brief(tk.labels)}</span>
              <span class="shrink-0 font-mono text-2xs text-faint">{tk.actionClasses.join(", ")}</span>
            </li>
          {/each}
        </ul>
        {#if next}<p class="mt-2 text-muted">{i18n.t("dial.next", { at: next.at, list: brief(next.labels) })}</p>{/if}
        {#if summary.floor.length}
          <p class="mt-2 flex items-start gap-1.5 text-muted" data-testid="dial-floor">
            <Icon name="lock" size={13} class="mt-px shrink-0" />
            <span>
              {i18n.t("dial.floor", { list: brief(summary.floor) })}
              <span class="block font-mono text-2xs text-faint">{summary.floorEntries.map((f) => f.actionClass).join(", ")}</span>
            </span>
          </p>
        {/if}
      {/if}

      <p class="mt-2 flex items-start gap-1.5 rounded-lg border border-line px-2.5 py-2 text-muted" data-testid="dial-midrun">
        <Icon name="activity" size={13} class="mt-px shrink-0" />
        <span>{i18n.t("dial.midRun")}{#if running.length} {i18n.t("dial.runningNow", { list: running.join(", ") })}{/if}</span>
      </p>

      <button data-testid="dial-history-toggle" type="button" class="btn btn-sm btn-ghost mt-2" aria-expanded={showHistory} onclick={() => (showHistory = !showHistory)}>
        <Icon name="clock" size={13} />{i18n.t("dial.history", { count: daemon.state.policyHistory.length })}
      </button>
      {#if showHistory}
        <ol class="mt-1 max-h-40 overflow-y-auto" aria-label={i18n.t("dial.historyLabel")} data-testid="dial-history">
          {#each history as c (c.id)}
            <li class="flex items-center gap-2 py-0.5 font-mono text-2xs">
              <span class="text-faint">{i18n.time(c.at)}</span>
              <span>{c.old ?? "—"} → {c.new}</span>
              <span class="ms-auto font-sans text-muted">{surfaceLabel(c.surface)} · {c.actor}</span>
            </li>
          {:else}
            <li class="py-1 text-muted">{i18n.t("dial.historyEmpty")}</li>
          {/each}
        </ol>
      {/if}
      {#if error || daemon.policyReadError}<p class="mt-2 text-danger" role="alert">{error ?? daemon.policyReadError}</p>{/if}
      {#if surface !== "settings"}
        <button type="button" class="btn btn-sm btn-ghost mt-1" data-testid="dial-open-settings" onclick={() => { ui.dialOpen = false; ui.showSettings("automation", "autonomy"); }}><Icon name="settings" size={13} />Open in Settings</button>
      {/if}
    </Popover.Content>
  </Popover.Portal>
</Popover.Root>
