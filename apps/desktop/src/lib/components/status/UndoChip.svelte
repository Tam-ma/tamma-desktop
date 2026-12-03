<!--
  In-place Undo chip (D6-5 AC2): lives 8 s, pauses while hovered or focused
  (never counts down under the cursor), and executes the exact inverse. After
  it expires the inverse stays in the Action History drawer.
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import { REVERSIBILITY, reversible } from "../../reversible/actions.svelte";
  import Icon from "../primitives/Icon.svelte";

  const chip = $derived(reversible.undo);
  const message = $derived.by(() => {
    if (!chip) return "";
    const r = chip.record;
    const action = i18n.t(REVERSIBILITY[r.kind].label);
    return r.until ? i18n.t("undo.messageUntil", { action, target: r.targetLabel, until: i18n.time(r.until) }) : i18n.t("undo.message", { action, target: r.targetLabel });
  });
</script>

{#if chip}
  <div
    class="fixed bottom-10 left-1/2 z-50 flex -translate-x-1/2 items-center gap-2 rounded-full border border-line bg-surface py-1.5 ps-3.5 pe-1.5 text-xs shadow-pop"
    role="group"
    aria-label={i18n.t("undo.region")}
    data-testid="undo-chip"
    data-paused={chip.paused || undefined}
    onmouseenter={() => reversible.pauseUndo()}
    onmouseleave={() => reversible.resumeUndo()}
    onfocusin={() => reversible.pauseUndo()}
    onfocusout={() => reversible.resumeUndo()}
  >
    <span>{message}</span>
    <button data-testid="undo-now" type="button" class="btn btn-sm" onclick={() => reversible.undoNow()}><Icon name="undo" size={13} />{i18n.t("undo.action")}</button>
    <button data-testid="undo-dismiss" type="button" class="icon-btn !size-6" aria-label={i18n.t("common.dismiss")} onclick={() => reversible.dismissUndo()}><Icon name="x" size={13} /></button>
  </div>
{/if}
