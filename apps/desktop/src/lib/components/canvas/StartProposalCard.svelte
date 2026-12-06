<script lang="ts">
  import { untrack } from "svelte";
  import { i18n } from "../../i18n/i18n.svelte";
  import type { OrcItem } from "../../ipc/types";
  import { startProposals } from "../../stores/startProposals.svelte";

  /** A start waiting for "Approve and start": the same card, and state, wherever it shows. */
  let { item, proposalId }: { item: Extract<OrcItem, { kind: "activity" }>; proposalId: string } = $props();

  const view = $derived(startProposals.view(item.projectId, proposalId));
  const waiting = $derived(startProposals.waiting(item.projectId, proposalId));
  const shownDetails = $derived(view?.details ?? item.details);
  $effect(() => {
    const projectId = item.projectId;
    const id = proposalId;
    untrack(() => startProposals.load(projectId, id));
  });
</script>

<div class="rounded-lg border border-warn/50 bg-surface-2 px-3 py-2 text-xs text-fg" data-testid="orc-start-proposal" data-project-id={item.projectId}>
  {item.label}
  {#if shownDetails.length}<p class="whitespace-pre-wrap" data-testid="orc-proposal-details">{shownDetails.join("\n")}</p>{/if}
  {#if view?.status === "loading"}<p class="text-2xs text-faint" data-testid="orc-proposal-loading">{i18n.t("chat.start.loading")}</p>{/if}
  {#if view?.status === "error"}
    <div class="mt-1 flex items-center gap-2" role="alert" data-testid="orc-proposal-error">
      <span class="text-danger">{view.loadError}</span>
      <button type="button" class="btn btn-sm" onclick={() => startProposals.load(item.projectId, proposalId)} data-testid="orc-proposal-retry">{i18n.t("chat.start.retry")}</button>
    </div>
  {/if}
  <div class="mt-1 flex flex-wrap items-center gap-2">
    <button class="btn btn-sm" disabled={!waiting} onclick={() => startProposals.approve(item.projectId, proposalId)} data-testid="orc-row-action">{i18n.t("chat.start.approve")}</button>
    <button class="btn btn-sm" disabled={!waiting} onclick={() => startProposals.dismiss(item.projectId, proposalId)} data-testid="orc-start-dismiss">{i18n.t("chat.start.dismiss")}</button>
  </div>
  {#if view?.actionError}<p class="mt-1 whitespace-pre-wrap text-danger" role="alert" data-testid="orc-start-action-error">{view.actionError}</p>{/if}
</div>
