<!--
  Shown once Tamma has dropped saved per-action custom levels, until the person
  dismisses it (remembered across restarts). Never replaced by other notices.
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import { customLevelsNoticePending, dismissCustomLevelsNotice } from "../../policy/custom-levels";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import Icon from "../primitives/Icon.svelte";

  let dismissed = $state<string | null>(null);
  const removedAt = $derived(daemon.customLevelsRemovedAt);
  const show = $derived(removedAt !== null && dismissed !== removedAt && customLevelsNoticePending(removedAt));

  function dismiss(): void {
    if (!removedAt) return;
    dismissCustomLevelsNotice(removedAt);
    dismissed = removedAt;
  }
</script>

{#if show}
  <div class="pop-surface fixed start-4 bottom-10 z-50 flex max-w-sm items-start gap-2 px-3 py-2.5 text-xs" role="status" data-testid="custom-levels-notice">
    <Icon name="info" size={14} class="mt-px shrink-0 text-faint" />
    <div class="flex flex-1 flex-col gap-1">
      <span>{i18n.t("autonomy.customLevelsRemoved")}</span>
      <button type="button" class="self-start font-medium text-accent underline underline-offset-2" onclick={() => ui.showSettings("automation", "autonomy")}>
        {i18n.t("autonomy.customLevelsRemoved.see")}
      </button>
    </div>
    <button type="button" class="icon-btn -m-1 !size-6" aria-label={i18n.t("autonomy.customLevelsRemoved.dismiss")} data-testid="custom-levels-notice-dismiss" onclick={dismiss}><Icon name="x" size={14} /></button>
  </div>
{/if}
