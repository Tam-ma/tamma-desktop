<!--
  The behaviour nobody had decided in one run (#1267), and what became of each point: kept,
  changed, or not asked about and why. The words are only in Tamma Desktop's own read of the
  run (`workflow.status` leaves `undecided` out for agents and other devices). Shows nothing
  when there is none or it cannot be read.
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import { undecidedOutcome, undecidedPoints, type UndecidedPoint } from "../../lawh/undecided";
  import { daemon } from "../../stores/daemon.svelte";

  let { workflowId }: { workflowId: string } = $props();
  let points = $state<UndecidedPoint[]>([]);

  $effect(() => {
    const id = workflowId;
    let active = true;
    points = [];
    Promise.resolve(daemon.call({ op: "workflow_status", workflow_id: id }))
      .then((raw) => {
        if (active) points = undecidedPoints(raw);
      })
      .catch(() => {});
    return () => {
      active = false;
    };
  });
</script>

{#if points.length}
  <details class="text-xs" data-testid="undecided-points">
    <summary class="cursor-pointer text-muted">{i18n.t("undecided.title", { count: points.length })}</summary>
    <ul class="mt-1 flex flex-col gap-2">
      {#each points as p (p.id)}
        <li class="border-t border-line pt-1.5" data-testid="undecided-point-{p.id}">
          <p class="break-words text-fg">{p.text}</p>
          {#if p.built}<p class="break-words text-muted">{i18n.t("undecided.built", { text: p.built })}</p>{/if}
          {#if p.other}<p class="break-words text-muted">{i18n.t("undecided.other", { text: p.other })}</p>{/if}
          <p class="break-words" data-testid="undecided-outcome-{p.id}">{undecidedOutcome(p)}</p>
        </li>
      {/each}
    </ul>
  </details>
{/if}
