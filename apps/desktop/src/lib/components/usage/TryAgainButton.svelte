<!--
  Try again for an out-of-usage account that can't tell us when it's back, with what it found.
  The same button on the account card, a waiting run, the model picker and a waiting thread.
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import { usage } from "../../stores/usage.svelte";

  let { id, label, disabled = false }: { id: string; label: string; disabled?: boolean } = $props();

  const result = $derived.by(() => {
    switch (usage.tried[id]) {
      case "back": return i18n.t("limits.triedBack");
      case "still_out": return i18n.t("limits.triedStillOut");
      case "too_soon": return i18n.t("limits.triedTooSoon");
      case "failed": return i18n.t("limits.triedFailed");
      case "resumed_work": return i18n.t("limits.triedResumedWork");
      case "next_task": return i18n.t("limits.triedNextTask", { account: label });
      default: return null;
    }
  });
</script>

<span class="inline-flex flex-wrap items-center gap-1">
  <button type="button" class="btn btn-sm" data-testid="try-again" aria-label={`${i18n.t("limits.tryAgain")}: ${label}`} disabled={disabled || usage.trying[id]} onclick={() => void usage.tryAgain(id)}>
    {i18n.t(usage.trying[id] ? "limits.trying" : "limits.tryAgain")}
  </button>
  {#if result}<span role="status" data-testid="try-again-result">{result}</span>{/if}
</span>
