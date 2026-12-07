<!--
  Tamma's chat ran out of usage: one click moves the conversation to the next ranked account
  that still has usage (`provider.routing.switch.accept`, Desktop only). The daemon checks the
  offer still stands; nothing switches without this click.
-->
<script lang="ts">
  import { startFailureMessage } from "../../ipc/transport";
  import type { ChatQuotaOffer } from "../../ipc/types";
  import { i18n } from "../../i18n/i18n.svelte";
  import { daemon } from "../../stores/daemon.svelte";
  import { usage } from "../../stores/usage.svelte";

  let { offer }: { offer: ChatQuotaOffer } = $props();

  let busy = $state(false);
  let done = $state(false);
  let error = $state("");
  const target = $derived(offer.switchTo);
  const label = $derived(target ? (usage.accounts.find((a) => a.id === target.instanceId)?.label || target.instanceId) : "");

  async function accept(): Promise<void> {
    if (!target || busy || done) return;
    busy = true;
    error = "";
    try {
      await daemon.call({
        op: "routing_switch_accept",
        workflow_id: offer.workflowId,
        offer_id: target.offerId,
        instance_id: target.instanceId,
        ...(target.model ? { model: target.model } : {}),
      });
      done = true;
    } catch (cause) {
      error = startFailureMessage(cause, i18n.t("chat.quota.switchFailed"));
    } finally {
      busy = false;
    }
  }
</script>

{#if target}
  <div class="mt-1.5 flex flex-wrap items-center gap-2 text-xs" data-testid="quota-switch-offer">
    {#if done}
      <p class="text-muted" role="status">{i18n.t("chat.quota.switched", { account: label })}</p>
    {:else}
      <button type="button" class="btn btn-sm" disabled={busy} onclick={accept}>{i18n.t("chat.quota.switch", { account: label })}</button>
    {/if}
    {#if error}<p class="text-warn" role="alert">{error}</p>{/if}
  </div>
{/if}
