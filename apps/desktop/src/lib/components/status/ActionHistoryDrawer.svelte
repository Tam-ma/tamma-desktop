<!--
  Persistent Action History (D6-5 AC3): every reversible action with actor,
  time and until-when, and its inverse inline while one exists. Focus returns
  to the invoking control when the drawer closes (D6-5 AC10).
-->
<script lang="ts">
  import { Dialog } from "bits-ui";
  import { i18n } from "../../i18n/i18n.svelte";
  import { REVERSIBILITY, reversible } from "../../reversible/actions.svelte";
  import { ui } from "../../stores/ui.svelte";
  import Icon from "../primitives/Icon.svelte";

  const rows = $derived(reversible.history.slice().reverse());
</script>

<Dialog.Root bind:open={reversible.historyOpen} onOpenChange={(open) => { if (open) ui.rememberFocus(); }}>
  <Dialog.Portal>
    <Dialog.Overlay class="fixed inset-0 z-40 bg-scrim" />
    <Dialog.Content
      onCloseAutoFocus={(e) => { if (ui.restoreFocus()) e.preventDefault(); }}
      class="fixed inset-y-0 end-0 z-50 flex w-[380px] max-w-[92vw] flex-col border-s border-line bg-surface shadow-pop"
      data-testid="action-history"
    >
      <div class="flex items-center gap-2 border-b border-line px-4 py-3">
        <Icon name="rotateCcw" size={16} class="text-faint" />
        <Dialog.Title class="flex-1 text-sm font-semibold">{i18n.t("history.title")}</Dialog.Title>
        <Dialog.Close class="icon-btn" aria-label={i18n.t("common.close")}><Icon name="x" size={15} /></Dialog.Close>
      </div>
      <Dialog.Description class="px-4 pt-2 text-xs text-muted">{i18n.t("history.description")}</Dialog.Description>
      <ol class="min-h-0 flex-1 overflow-y-auto p-3" aria-label={i18n.t("history.title")}>
        {#each rows as r (r.id)}
          <li class="mb-1.5 flex items-start gap-2 rounded-lg border border-line px-3 py-2 text-xs" data-testid="history-row">
            <div class="min-w-0 flex-1">
              <p class="font-medium">{i18n.t(REVERSIBILITY[r.kind].label)} · <span class="text-muted">{r.targetLabel}</span></p>
              <p class="text-2xs text-faint">
                {i18n.t("history.meta", { actor: r.actor, time: i18n.time(r.at) })}{#if r.until} · {i18n.t("history.until", { until: i18n.time(r.until) })}{/if}{#if REVERSIBILITY[r.kind].class === "with_cost"} · {i18n.t("history.withCost")}{/if}
              </p>
            </div>
            {#if r.undoneBy}
              <span class="chip !h-5 text-2xs text-faint">{i18n.t("history.undone")}</span>
            {:else}
              <button data-testid="history-revert-{r.id}" type="button" class="btn btn-sm" onclick={() => reversible.revert(r.id)}>{i18n.t(REVERSIBILITY[REVERSIBILITY[r.kind].inverse].label)}</button>
            {/if}
          </li>
        {:else}
          <li class="flex flex-col items-center gap-2 px-4 py-10 text-center text-xs text-muted" data-testid="history-empty">
            <Icon name="rotateCcw" size={24} class="text-faint" />
            <h2 class="text-sm font-semibold text-fg">{i18n.t("history.emptyTitle")}</h2>
            {i18n.t("history.emptyBody")}
          </li>
        {/each}
      </ol>
    </Dialog.Content>
  </Dialog.Portal>
</Dialog.Root>
