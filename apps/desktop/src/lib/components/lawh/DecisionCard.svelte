<!--
  DecisionCard (D5-3 + D6-3): one component for Inbox rows, the right pane and
  the Reading Room. Answers go to `tamma-lawh` via `lawh.decision_answer` (CAS on
  revision + answer sequence); vote counts, confirmed vote, agreement and locked
  state render strictly from daemon-confirmed data (never optimistic).
  Always-escalate decisions need an explicit acknowledgement. A lost CAS race
  refreshes from the daemon and renders an honest conflict alert (role=alert).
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
  import ReviewThread from "../review/ReviewThread.svelte";
  import DocumentPreview from "./DocumentPreview.svelte";

  let { decision, compact = false, highlighted = false }: { decision: LawhDecision; compact?: boolean; highlighted?: boolean } = $props();

  let busy = $state(false);
  let draft = $state<string | null>(null);
  let feedback = $state("");
  let error = $state<string | null>(null);
  let conflict = $state<string | null>(null);
  let ack = $state(false);
  let askConflict = $state<number | null>(null);
  const total = $derived(decision.options.reduce((n, o) => n + o.votes, 0));
  const locked = $derived(decision.lockedOption !== null || decision.lawhStatus === "withdrawn");
  const isTask = $derived(decision.source === "task" || decision.id.startsWith("task-"));
  const selected = $derived(draft ?? decision.myVote);
  const needsFeedback = $derived(isTask && selected === "request_revision");
  const project = $derived(daemon.state.projects.find((p) => p.id === decision.projectId)?.name ?? decision.projectId);
  const leading = $derived(decision.options.reduce((m, o) => Math.max(m, o.votes), 0));
  const quorum = $derived(decision.quorum ?? 1);
  const selectedOption = $derived(decision.options.find((o) => o.id === selected) ?? null);
  const willSettle = $derived(
    isTask ? selected !== "escalate" : quorum <= 1 || (selectedOption !== null && selectedOption.votes + (selected === decision.myVote ? 0 : 1) >= quorum),
  );
  const canSubmit = $derived(
    !locked &&
      selected !== null &&
      (decision.severity !== "always_escalate" || ack) &&
      (!needsFeedback || feedback.trim().length > 0) &&
      !busy &&
      !(decision.myVote !== null && selected === decision.myVote),
  );
  const flags = $derived(reversible.flagsOf(decision.id));
  const snoozed = $derived(reversible.isSnoozed(decision.id));

  $effect(() => {
    if (locked) {
      error = null;
      conflict = null;
      draft = null;
      feedback = "";
    }
  });

  function choose(optionId: string): void {
    if (locked || busy) return;
    draft = optionId;
    error = null;
    conflict = null;
  }

  async function submit(optionId: string): Promise<void> {
    busy = true;
    error = null;
    conflict = null;
    try {
      const notes = feedback.trim();
      const r = await daemon.answerDecision(decision.id, optionId, notes ? { notes } : {});
      if (r.state === "committed") {
        draft = null;
        feedback = "";
        if (r.settled) {
          announcer.announce("decision", { title: decision.title, state: i18n.t("decision.locked") });
        }
      } else if (r.state === "conflict") {
        draft = null;
        const by = decision.decidedBy;
        conflict = by
          ? i18n.t("decision.conflictBy", { who: by.who, surface: by.surface, time: i18n.time(by.at) })
          : i18n.t("decision.conflict");
        announcer.announce("error", { message: conflict });
      } else {
        error = r.reason ?? i18n.t("decision.notRecorded", { state: r.state });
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
        <DropdownMenu.Content class="z-50 min-w-48 pop-surface p-1 text-xs" align="end">
          <DropdownMenu.Item class="flex cursor-default items-center gap-2 rounded px-2 py-1.5 data-highlighted:bg-active" onSelect={() => act(flags.pinned ? "unpin" : "pin")}>
            <Icon name="target" size={13} />{i18n.t(flags.pinned ? "action.unpin" : "action.pin")}
          </DropdownMenu.Item>
          {#if snoozed}
            <DropdownMenu.Item class="flex cursor-default items-center gap-2 rounded px-2 py-1.5 data-highlighted:bg-active" onSelect={() => act("unsnooze")}><Icon name="clock" size={13} />{i18n.t("action.unsnooze")}</DropdownMenu.Item>
          {:else}
            {#each snoozePresets(Date.now()) as p (p.id)}
              <DropdownMenu.Item class="flex cursor-default items-center gap-2 rounded px-2 py-1.5 data-highlighted:bg-active" onSelect={() => act("snooze", { until: p.until })}>
                <Icon name="clock" size={13} />{i18n.t(`snooze.${p.id}`)}<span class="ms-auto font-mono text-faint">{i18n.time(p.until)}</span>
              </DropdownMenu.Item>
            {/each}
          {/if}
          <DropdownMenu.Item class="flex cursor-default items-center gap-2 rounded px-2 py-1.5 data-highlighted:bg-active" onSelect={() => act(flags.archived ? "unarchive" : "archive")}>
            <Icon name="inbox" size={13} />{i18n.t(flags.archived ? "action.unarchive" : "action.archive")}
          </DropdownMenu.Item>
          <DropdownMenu.Separator class="my-1 h-px bg-line" />
          <DropdownMenu.Item class="flex cursor-default items-center gap-2 rounded px-2 py-1.5 data-highlighted:bg-active" onSelect={() => ui.openView("lineage")}><Icon name="layers" size={13} />{i18n.t("decision.lineage")}</DropdownMenu.Item>
          <DropdownMenu.Item class="flex cursor-default items-center gap-2 rounded px-2 py-1.5 data-highlighted:bg-active" onSelect={() => (reversible.historyOpen = true)}><Icon name="rotateCcw" size={13} />{i18n.t("history.title")}</DropdownMenu.Item>
        </DropdownMenu.Content>
      </DropdownMenu.Portal>
    </DropdownMenu.Root>
  </div>
  <h3 id="decision-title-{decision.id}" class="mt-2 text-sm leading-snug font-semibold">{decision.title}</h3>
  {#if decision.context}<p class="mt-1 text-2xs text-muted" data-testid="decision-context"><Icon name="info" size={11} class="me-1 inline" />{decision.context}</p>{/if}
  {#if decision.summary && (!compact || isTask)}<p class="mt-1 text-muted">{decision.summary}</p>{/if}
  {#if decision.documentBody || decision.documentId}
    {#if decision.workflowId && (decision.documentType === "plan" || decision.documentType === "review")}
      <ReviewThread workflowId={decision.workflowId} kind={decision.documentType === "plan" ? "plan" : "diff"} documentId={decision.documentId} />
    {/if}
    <DocumentPreview {decision} maxHeight={compact ? "14rem" : "22rem"} />
  {/if}

  {#if askConflict !== null}
    <div class="mt-2 flex flex-wrap items-center gap-2 rounded-lg border border-warn/40 bg-warn/10 px-2.5 py-2" data-testid="pin-snooze-conflict">
      <span class="flex-1">{i18n.t("reversible.conflict")}</span>
      <button type="button" class="btn btn-sm" onclick={() => act("snooze", { until: askConflict ?? undefined, resolution: "snooze_wins" })}>{i18n.t("reversible.snoozeWins")}</button>
      <button type="button" class="btn btn-sm" onclick={() => (askConflict = null)}>{i18n.t("reversible.pinWins")}</button>
    </div>
  {/if}

  {#if quorum > 1}
    <div class="mt-3" data-testid="agreement">
      <div class="flex justify-between text-2xs text-muted"><span>{i18n.t("decision.agreement")}</span><span class="font-mono tabular-nums">{i18n.t("decision.agreementCount", { count: Math.min(leading, quorum), quorum })}</span></div>
      <div class="mt-1 h-1 overflow-hidden rounded-full bg-raised" role="meter" aria-valuemin={0} aria-valuemax={quorum} aria-valuenow={Math.min(leading, quorum)} aria-label={i18n.t("decision.agreement")}>
        <div class="h-full bg-accent" style:width="{(Math.min(leading, quorum) / quorum) * 100}%"></div>
      </div>
    </div>
  {/if}

  {#if decision.options.length}
    <div class="mt-3 flex flex-col gap-1.5" role="radiogroup" aria-label={i18n.t("decision.options", { title: decision.title })}>
      {#each decision.options as o (o.id)}
        {@const share = total === 0 ? 0 : Math.round((o.votes / total) * 100)}
        {@const picked = selected === o.id}
        {@const confirmedVote = decision.myVote === o.id}
        {@const final = decision.lockedOption === o.id}
        <button
          type="button"
          role="radio"
          aria-checked={picked}
          aria-label={i18n.t("decision.vote", { label: o.label })}
          disabled={locked || busy}
          class="relative overflow-hidden rounded-lg border px-3 py-2 text-start transition-colors {final ? 'border-ok bg-ok/5' : picked ? 'border-accent' : 'border-line hover:border-border'} disabled:cursor-default"
          onclick={() => choose(o.id)}
        >
          <span class="absolute inset-y-0 start-0 bg-accent/10" style:width="{share}%" aria-hidden="true"></span>
          <span class="relative flex items-center gap-2">
            <Icon name={final ? "lock" : picked ? "checkCircle" : "circleDashed"} size={14} class={final ? "text-ok" : picked ? "text-accent" : "text-faint"} />
            <span class="min-w-0 flex-1">
              <span class="font-medium">{o.label}</span>
              {#if o.recommended}<span class="ms-1 text-2xs text-accent">{i18n.t("decision.recommended")}</span>{/if}
              {#if confirmedVote && !final}<span class="ms-1 text-2xs text-ok" data-testid="confirmed-vote">{i18n.t("decision.yourVote")}</span>{/if}
              {#if o.detail && !compact}<span class="block text-2xs text-muted">{o.detail}</span>{/if}
            </span>
            <span class="font-mono text-muted tabular-nums">{o.votes}</span>
          </span>
        </button>
      {/each}
    </div>
  {/if}

  {#if locked && decision.decidedBy}
    <p class="mt-2 text-2xs text-muted" data-testid="decided-by">{i18n.t("decision.decidedBy", { who: decision.decidedBy.who, surface: decision.decidedBy.surface, time: i18n.time(decision.decidedBy.at) })}</p>
  {/if}

  {#if !locked && decision.options.length}
    {#if needsFeedback}
      <label class="mt-3 flex flex-col gap-1 text-2xs text-muted">
        <span>{i18n.t("decision.feedbackLabel")}</span>
        <textarea
          rows="2"
          class="field w-full resize-y text-xs"
          placeholder={i18n.t("decision.feedbackPlaceholder")}
          bind:value={feedback}
          disabled={busy}
          data-testid="decision-feedback"
        ></textarea>
      </label>
    {/if}
    {#if decision.severity === "always_escalate"}
      <label class="mt-3 flex items-start gap-2 text-2xs text-muted">
        <input type="checkbox" class="mt-0.5 accent-[var(--color-danger)]" bind:checked={ack} />
        {i18n.t("decision.ack")}
      </label>
    {/if}
    <div class="mt-3 flex items-center gap-2">
      <span class="text-2xs text-muted">
        {#if decision.myVote && selected === decision.myVote}
          {i18n.t("decision.voteRecorded")}
        {:else if selected}
          {i18n.t("decision.confirmToRecord")}
        {:else}
          {i18n.t("decision.voteThenLock")}
        {/if}
      </span>
      <button type="button" class="btn btn-sm btn-primary ms-auto" disabled={!canSubmit} onclick={() => selected && void submit(selected)} data-testid="decision-submit">
        <Icon name={willSettle ? "lock" : "checkCircle"} size={13} />{busy ? i18n.t("decision.recording") : willSettle ? i18n.t("decision.lock") : i18n.t("decision.submitVote")}
      </button>
    </div>
  {/if}
  {#if !locked && conflict}<p class="mt-2 rounded-lg border border-danger/40 bg-danger/10 px-2.5 py-2 text-danger" role="alert" data-testid="decision-conflict">{conflict}</p>{/if}
  {#if !locked && error}<p class="mt-2 text-danger" role="alert" data-testid="decision-error">{error}</p>{/if}
</article>
