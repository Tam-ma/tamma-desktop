<!--
  Reading Room inbox (D5-3): every Lawh decision across projects, pending
  first. Decisions are voted and locked inline; the right pane's Lawh tab is
  the same interactive card for the current project.
-->
<script lang="ts">
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import DecisionCard from "../lawh/DecisionCard.svelte";
  import Icon from "../primitives/Icon.svelte";

  let filter = $state<"pending" | "decided" | "all">("pending");
  const decisions = $derived(
    daemon.state.decisions
      .filter((d) => filter === "all" || d.status === filter)
      .slice()
      .sort((a, b) => (a.status === b.status ? b.at - a.at : a.status === "pending" ? -1 : 1)),
  );
  const counts = $derived({
    pending: daemon.state.decisions.filter((d) => d.status === "pending").length,
    decided: daemon.state.decisions.filter((d) => d.status === "decided").length,
    all: daemon.state.decisions.length,
  });
  const FILTERS = [
    { id: "pending", label: "Pending" },
    { id: "decided", label: "Decided" },
    { id: "all", label: "All" },
  ] as const;
</script>

<div class="mx-auto flex max-w-3xl flex-col gap-4 p-5" data-testid="reading-room">
  <div class="flex flex-wrap items-center gap-2">
    <div class="inline-flex rounded-lg border border-border bg-surface p-0.5" role="group" aria-label="Filter decisions">
      {#each FILTERS as f (f.id)}
        <button type="button" class="flex h-7 items-center gap-1.5 rounded-md px-3 text-xs font-medium {filter === f.id ? 'bg-raised' : 'text-muted hover:text-fg'}" aria-pressed={filter === f.id} onclick={() => (filter = f.id)}>
          {f.label}<span class="font-mono text-[10px] text-muted">{counts[f.id]}</span>
        </button>
      {/each}
    </div>
    <button type="button" class="btn btn-sm btn-ghost ml-auto" onclick={() => ui.openRight("lawh")}><Icon name="panelRight" size={14} />Open in right pane</button>
  </div>
  {#each decisions as d (d.id)}
    <DecisionCard decision={d} highlighted={ui.focusDecision === d.id} />
  {:else}
    <div class="card flex flex-col items-center gap-2 p-10 text-center text-sm text-muted">
      <Icon name="inbox" size={28} class="text-faint" />
      {filter === "pending" ? "Inbox zero — nothing is waiting on you." : "No decisions here yet."}
    </div>
  {/each}
</div>
