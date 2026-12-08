<!--
  The list of what Tamma AI receives, shown before the first request is sent (Settings and the
  message box). The items come from `TAMMA_AI_SENT_ITEMS`, which follows the privacy policy, and
  the privacy policy link sits right under them.
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import { TAMMA_AI_SENT_ITEMS } from "../../legal/links";
  import LegalLinks from "./LegalLinks.svelte";

  let { place }: { place: string } = $props();
</script>

<div class="flex flex-col gap-1" data-testid={`tamma-ai-sent-${place}`}>
  <p>{i18n.t("tammaAi.sent.intro")}</p>
  <ul class="list-disc ps-5" data-testid={`tamma-ai-sent-list-${place}`}>
    {#each TAMMA_AI_SENT_ITEMS as item (item)}
      <li>{i18n.t(item)}</li>
    {/each}
  </ul>
  <p data-testid={`tamma-ai-sent-never-${place}`}>{i18n.t("tammaAi.sent.never")}</p>
  <LegalLinks links={["privacy"]} {place} />
</div>
