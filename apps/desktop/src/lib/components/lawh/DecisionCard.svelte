<!--
  DecisionCard (D5-3 + D6-3): one component for Inbox rows, the right pane and
  the Reading Room. Vote (revisable) and lock (final) are receipted daemon
  commands; counts, agreement and the locked state render only from daemon
  events. Always-escalate decisions need an explicit acknowledgement. A lost
  CAS race renders "already decided by …" (role=alert) — never silent loss.
  Pin / snooze / archive are reversible (8 s undo + history) and never touch
  the pending-decision badge.
-->
<script lang="ts">
  import { DropdownMenu } from "bits-ui";
  import { announcer } from "../../a11y/announcer.svelte";
  import { i18n } from "../../i18n/i18n.svelte";
  import type { LawhDecision } from "../../ipc/types";
  import { reversible, snoozePresets, type PerformOptions, type ReversibleKind } from "../../reversible/actions.svelte";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import Icon from "../primitives/Icon.svelte";

  let { decision, compact = false, highlighted = false }: { decision: LawhDecision; compact?: boolean; highlighted?: boolean } = $props();

  let busy = $state(false);
  let error = $state<string | null>(null);
  let conflict = $state<string | null>(null);
  let ack = $state(false);
  let askConflict = $state<number | null>(null);
  const total = $derived(decision.options.reduce((n, o) => n + o.votes, 0));
  const locked = $derived(decision.lockedOption !== null);
  const choice = $derived(decision.myVote);
  const project = $derived(daemon.state.projects.find((p) => p.id === decision.projectId)?.name ?? decision.projectId);
  const canLock = $derived(!locked && choice !== null && (decision.severity !== "always_escalate" || ack) && !busy);
  const leading = $derived(decision.options.reduce((m, o) => Math.max(m, o.votes), 0));
  const quorum = $derived(decision.quorum ?? 0);
  const flags = $derived(reversible.flagsOf(decision.id));
  const snoozed = $derived(reversible.isSnoozed(decision.id));

  async function run(fn: () => Promise<{ state: string; reason?: string }>, isLock = false): Promise<void> {
    busy = true;
    error = null;
    try {
      const r = await fn();
      if (r.state !== "committed") {
        const reason = r.reason ?? i18n.t("decision.notRecorded", { state: r.state });
        // CAS: someone else locked first. Render the honest conflict, not a generic error.
        if (isLock && /already/i.test(reason)) {
          const by = decision.decidedBy;
          conflict = by ? i18n.t("decision.conflictBy", { who: by.who, surface: by.surface, time: i18n.time(by.at) }) : i18n.t("decision.conflict");
          announcer.announce("error", { message: conflict });
        } else error = reason;
      } else if (isLock) {
        announcer.announce("decision", { title: decision.title, state: i18n.t("decision.locked") });
      }
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      busy = false;
    }
  }

  function act(kind: ReversibleKind, opts: PerformOptions = {}): void {
    const r = reversible.perform(kind, decision.id, decision.title, opts);
    if (!r.ok && r.reason === "conflict_pinned") askConflict = opts.until ?? null;
    else askConflict = null;
  }
</script>

<article
  class="card p-4 text-xs {highlighted ? 'ring-2 ring-accent' : ''} {decision.severity === 'always_escalate' && !locked ? 'border-danger/50' : ''}"
  aria-labelledby="decision-title-{decision.id}"
  data-testid="decision-{decision.id}"
>
  <div class="flex flex-wrap items-center gap-1.5">
    {#if locked}
      <span class="chip border-ok/40 bg-ok/10 text-ok"><Icon name="lock" size={11} />{i18n.t("decision.locked")}</span>
    {:else}
      <span class="chip border-warn/40 bg-warn/10 text-warn" data-testid="decision-required"><Icon name="flag" size={11} />{i18n.t("decision.pending")}</span>
    {/if}
    {#if decision.severity === "always_escalate"}
      <span class="chip border-danger/40 bg-danger/10 text-danger"><Icon name="alert" size={11} />{i18n.t("decision.alwaysEscalate")}</span>
    {/if}
    {#if flags.pinned}<span class="chip text-accent-2" data-testid="pinned-chip"><Icon name="target" size={11} />{i18n.t("decision.pinned")}</span>{/if}
    {#if snoozed && flags.snoozedUntil}<span class="chip text-muted" data-testid="snoozed-chip"><Icon name="clock" size={11} />{i18n.t("decision.snoozedUntil", { time: i18n.time(flags.snoozedUntil) })}</span>{/if}
    <span class="ms-auto truncate text-muted">{project} · {decision.id}</span>
    <DropdownMenu.Root>
      <DropdownMenu.Trigger class="icon-btn !size-6" aria-label={i18n.t("decision.more", { title: decision.title })}><Icon name="chevronDown" size={13} /></DropdownMenu.Trigger>
      <DropdownMenu.Portal>
        <DropdownMenu.Content class="z-50 min-w-48 rounded-lg border border-border bg-surface p-1 text-xs shadow-xl" align="end">
          <DropdownMenu.Item class="flex cursor-default items-center gap-2 rounded px-2 py-1.5 data-highlighted:bg-raised" onSelect={() => act(flags.pinned ? "unpin" : "pin")}>
            <Icon name="target" size={13} />{i18n.t(flags.pinned ? "action.unpin" : "action.pin")}
          </DropdownMenu.Item>
          {#if snoozed}
            <DropdownMenu.Item class="flex cursor-default items-center gap-2 rounded px-2 py-1.5 data-highlighted:bg-raised" onSelect={() => act("unsnooze")}><Icon name="clock" size={13} />{i18n.t("action.unsnooze")}</DropdownMenu.Item>
          {:else}
            {#each snoozePresets(Date.now()) as p (p.id)}
              <DropdownMenu.Item class="flex cursor-default items-center gap-2 rounded px-2 py-1.5 data-highlighted:bg-raised" onSelect={() => act("snooze", { until: p.until })}>
                <Icon name="clock" size={13} />{i18n.t(`snooze.${p.id}`)}<span class="ms-auto font-mono text-faint">{i18n.time(p.until)}</span>
              </DropdownMenu.Item>
            {/each}
          {/if}
          <DropdownMenu.Item class="flex cursor-default items-center gap-2 rounded px-2 py-1.5 data-highlighted:bg-raised" onSelect={() => act(flags.archived ? "unarchive" : "archive")}>
            <Icon name="inbox" size={13} />{i18n.t(flags.archived ? "action.unarchive" : "action.archive")}
          </DropdownMenu.Item>
          <DropdownMenu.Separator class="my-1 h-px bg-border" />
          <DropdownMenu.Item class="flex cursor-default items-center gap-2 rounded px-2 py-1.5 data-highlighted:bg-raised" onSelect={() => ui.openView("lineage")}><Icon name="layers" size={13} />{i18n.t("decision.lineage")}</DropdownMenu.Item>
          <DropdownMenu.Item class="flex cursor-default items-center gap-2 rounded px-2 py-1.5 data-highlighted:bg-raised" onSelect={() => (reversible.historyOpen = true)}><Icon name="rotateCcw" size={13} />{i18n.t("history.title")}</DropdownMenu.Item>
        </DropdownMenu.Content>
      </DropdownMenu.Portal>
    </DropdownMenu.Root>
  </div>
  <h3 id="decision-title-{decision.id}" class="mt-2 text-sm leading-snug font-semibold">{decision.title}</h3>
  {#if decision.context}<p class="mt-1 text-[11px] text-muted" data-testid="decision-context"><Icon name="info" size={11} class="me-1 inline" />{decision.context}</p>{/if}
  {#if decision.summary && !compact}<p class="mt-1 text-muted">{decision.summary}</p>{/if}

  {#if askConflict !== null}
    <div class="mt-2 flex flex-wrap items-center gap-2 rounded-lg border border-warn/40 bg-warn/10 px-2.5 py-2" data-testid="pin-snooze-conflict">
      <span class="flex-1">{i18n.t("reversible.conflict")}</span>
      <button type="button" class="btn btn-sm" onclick={() => act("snooze", { until: askConflict ?? undefined, resolution: "snooze_wins" })}>{i18n.t("reversible.snoozeWins")}</button>
      <button type="button" class="btn btn-sm" onclick={() => (askConflict = null)}>{i18n.t("reversible.pinWins")}</button>
    </div>
  {/if}

  {#if quorum > 1}
    <div class="mt-3" data-testid="agreement">
      <div class="flex justify-between text-[11px] text-muted"><span>{i18n.t("decision.agreement")}</span><span class="font-mono tabular-nums">{i18n.t("decision.agreementCount", { count: Math.min(leading, quorum), quorum })}</span></div>
      <div class="mt-1 h-1 overflow-hidden rounded-full bg-raised" role="meter" aria-valuemin={0} aria-valuemax={quorum} aria-valuenow={Math.min(leading, quorum)} aria-label={i18n.t("decision.agreement")}>
        <div class="h-full bg-accent" style:width="{(Math.min(leading, quorum) / quorum) * 100}%"></div>
      </div>
    </div>
  {/if}

  {#if decision.options.length}
    <div class="mt-3 flex flex-col gap-1.5" role="radiogroup" aria-label={i18n.t("decision.options", { title: decision.title })}>
      {#each decision.options as o (o.id)}
        {@const share = total === 0 ? 0 : Math.round((o.votes / total) * 100)}
        {@const mine = choice === o.id}
        {@const final = decision.lockedOption === o.id}
        <button
          type="button"
          role="radio"
          aria-checked={mine}
          aria-label={i18n.t("decision.vote", { label: o.label })}
          disabled={locked || busy}
          class="relative overflow-hidden rounded-lg border px-3 py-2 text-start transition-colors {final ? 'border-ok bg-ok/5' : mine ? 'border-accent' : 'border-border hover:border-border-strong'} disabled:cursor-default"
          onclick={() => void run(() => daemon.voteDecision(decision.id, o.id))}
        >
          <span class="absolute inset-y-0 start-0 bg-accent/10" style:width="{share}%" aria-hidden="true"></span>
          <span class="relative flex items-center gap-2">
            <Icon name={final ? "lock" : mine ? "checkCircle" : "circleDashed"} size={14} class={final ? "text-ok" : mine ? "text-accent" : "text-faint"} />
            <span class="min-w-0 flex-1">
              <span class="font-medium">{o.label}</span>
              {#if o.recommended}<span class="ms-1 text-[10px] text-accent">{i18n.t("decision.recommended")}</span>{/if}
              {#if o.detail && !compact}<span class="block text-[11px] text-muted">{o.detail}</span>{/if}
            </span>
            <span class="font-mono text-muted tabular-nums">{o.votes}</span>
          </span>
        </button>
      {/each}
    </div>
  {/if}

  {#if locked && decision.decidedBy}
    <p class="mt-2 text-[11px] text-muted" data-testid="decided-by">{i18n.t("decision.decidedBy", { who: decision.decidedBy.who, surface: decision.decidedBy.surface, time: i18n.time(decision.decidedBy.at) })}</p>
  {/if}

  {#if !locked && decision.options.length}
    {#if decision.severity === "always_escalate"}
      <label class="mt-3 flex items-start gap-2 text-[11px] text-muted">
        <input type="checkbox" class="mt-0.5 accent-[var(--color-danger)]" bind:checked={ack} />
        {i18n.t("decision.ack")}
      </label>
    {/if}
    <div class="mt-3 flex items-center gap-2">
      <span class="text-[11px] text-muted">{choice ? i18n.t("decision.voteIn") : i18n.t("decision.voteThenLock")}</span>
      <button type="button" class="btn btn-sm btn-primary ms-auto" disabled={!canLock} onclick={() => choice && void run(() => daemon.lockDecision(decision.id, choice), true)}>
        <Icon name="lock" size={13} />{i18n.t("decision.lock")}
      </button>
    </div>
  {/if}
  {#if conflict}<p class="mt-2 rounded-lg border border-danger/40 bg-danger/10 px-2.5 py-2 text-danger" role="alert" data-testid="decision-conflict">{conflict}</p>{/if}
  {#if error}<p class="mt-2 text-danger" role="alert">{error}</p>{/if}
</article>
