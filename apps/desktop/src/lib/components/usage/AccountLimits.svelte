<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import { usage } from "../../stores/usage.svelte";

  let { id, disabled = false }: { id: string; disabled?: boolean } = $props();
  const account = $derived(usage.accounts.find((a) => a.id === id));
  const windows = $derived(account?.windows.filter((w) => w.usedPct !== null) ?? []);
  const error = $derived(usage.failures[id] || account?.failure);
</script>

<div class="space-y-1 text-xs text-muted">
  {#each windows as w (w.id)}
    <p>{i18n.t("limits.left", {window: w.label, percent: Math.round(100 - (w.usedPct ?? 0))})}
      · {w.resetsAt ? i18n.t("limits.reset", {time: new Date(w.resetsAt).toLocaleString()}) : i18n.t("limits.noReset")}</p>
  {/each}
  {#if error}<p class="text-warn" role="status">{error}</p>
  {:else if account?.reason === "auth_required"}<p>{i18n.t("limits.auth")}</p>
  {:else if account?.reason === "unsupported" || (account?.checkedAt && !windows.length)}
    <p>{i18n.t("limits.unsupported")}</p>
  {/if}
  <div class="flex items-center gap-2">
    <span>{account?.checkedAt ? i18n.t("limits.checked", {time: new Date(account.checkedAt).toLocaleString()}) : i18n.t("limits.pending")}</span>
    <button type="button" class="btn btn-sm" disabled={disabled || account?.checkEnabled === false || usage.checking[id]} onclick={() => void usage.checkAccount(id)}>
      {i18n.t(usage.checking[id] ? "limits.checking" : "limits.check")}
    </button>
  </div>
</div>
