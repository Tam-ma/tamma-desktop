<!--
  Interactive Lawh decision: vote (revisable) and lock (final). Both are
  receipted daemon commands (`LAWH.DECISION.VOTED` / `.LOCKED` live); counts
  and the locked state render only from the daemon's events. Always-escalate
  decisions need an explicit acknowledgement before locking.
-->
<script lang="ts">
  import type { LawhDecision } from "../../ipc/types";
  import { daemon } from "../../stores/daemon.svelte";
  import Icon from "../primitives/Icon.svelte";

  let { decision, compact = false, highlighted = false }: { decision: LawhDecision; compact?: boolean; highlighted?: boolean } = $props();

  let busy = $state(false);
  let error = $state<string | null>(null);
  let ack = $state(false);
  const total = $derived(decision.options.reduce((n, o) => n + o.votes, 0));
  const locked = $derived(decision.lockedOption !== null);
  const choice = $derived(decision.myVote);
  const project = $derived(daemon.state.projects.find((p) => p.id === decision.projectId)?.name ?? decision.projectId);
  const canLock = $derived(!locked && choice !== null && (decision.severity !== "always_escalate" || ack) && !busy);

  async function run(fn: () => Promise<{ state: string; reason?: string }>): Promise<void> {
    busy = true;
    error = null;
    try {
      const r = await fn();
      if (r.state !== "committed") error = r.reason ?? `not recorded (${r.state})`;
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      busy = false;
    }
  }
</script>

<article
  class="card p-4 text-xs {highlighted ? 'ring-2 ring-accent' : ''} {decision.severity === 'always_escalate' && !locked ? 'border-danger/50' : ''}"
  aria-label="Decision {decision.title}"
  data-testid="decision-{decision.id}"
>
  <div class="flex flex-wrap items-center gap-1.5">
    {#if locked}
      <span class="chip border-ok/40 bg-ok/10 text-ok"><Icon name="lock" size={11} />Locked</span>
    {:else}
      <span class="chip border-warn/40 bg-warn/10 text-warn"><Icon name="flag" size={11} />Pending</span>
    {/if}
    {#if decision.severity === "always_escalate"}
      <span class="chip border-danger/40 bg-danger/10 text-danger"><Icon name="alert" size={11} />Always-escalate</span>
    {/if}
    <span class="ml-auto truncate text-muted">{project} · {decision.id}</span>
  </div>
  <h3 class="mt-2 text-sm leading-snug font-semibold">{decision.title}</h3>
  {#if decision.summary && !compact}<p class="mt-1 text-muted">{decision.summary}</p>{/if}

  {#if decision.options.length}
    <div class="mt-3 flex flex-col gap-1.5" role="radiogroup" aria-label="Options for {decision.title}">
      {#each decision.options as o (o.id)}
        {@const share = total === 0 ? 0 : Math.round((o.votes / total) * 100)}
        {@const mine = choice === o.id}
        {@const final = decision.lockedOption === o.id}
        <button
          type="button"
          role="radio"
          aria-checked={mine}
          aria-label="Vote {o.label}"
          disabled={locked || busy}
          class="relative overflow-hidden rounded-lg border px-3 py-2 text-left transition-colors {final ? 'border-ok bg-ok/5' : mine ? 'border-accent' : 'border-border hover:border-border-strong'} disabled:cursor-default"
          onclick={() => void run(() => daemon.voteDecision(decision.id, o.id))}
        >
          <span class="absolute inset-y-0 left-0 bg-accent/10" style:width="{share}%" aria-hidden="true"></span>
          <span class="relative flex items-center gap-2">
            <Icon name={final ? "lock" : mine ? "checkCircle" : "circleDashed"} size={14} class={final ? "text-ok" : mine ? "text-accent" : "text-faint"} />
            <span class="min-w-0 flex-1">
              <span class="font-medium">{o.label}</span>
              {#if o.recommended}<span class="ml-1 text-[10px] text-accent">recommended</span>{/if}
              {#if o.detail && !compact}<span class="block text-[11px] text-muted">{o.detail}</span>{/if}
            </span>
            <span class="font-mono text-muted tabular-nums">{o.votes}</span>
          </span>
        </button>
      {/each}
    </div>
  {/if}

  {#if !locked && decision.options.length}
    {#if decision.severity === "always_escalate"}
      <label class="mt-3 flex items-start gap-2 text-[11px] text-muted">
        <input type="checkbox" class="mt-0.5 accent-[var(--color-danger)]" bind:checked={ack} />
        I understand this action is always-escalate (e.g. force-push) and approve it explicitly.
      </label>
    {/if}
    <div class="mt-3 flex items-center gap-2">
      <span class="text-[11px] text-muted">{choice ? "Your vote is in — you can still change it." : "Vote for an option, then lock it."}</span>
      <button type="button" class="btn btn-sm btn-primary ml-auto" disabled={!canLock} onclick={() => choice && void run(() => daemon.lockDecision(decision.id, choice))}>
        <Icon name="lock" size={13} />Lock decision
      </button>
    </div>
  {/if}
  {#if error}<p class="mt-2 text-danger" role="alert">{error}</p>{/if}
</article>
