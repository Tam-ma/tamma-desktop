<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import { usage } from "../../stores/usage.svelte";
  import LimitBar from "./LimitBar.svelte";

  let { id, disabled = false }: { id: string; disabled?: boolean } = $props();
  const account = $derived(usage.accounts.find((a) => a.id === id));
  // The bar already shows the binding window; list the others under it.
  const windows = $derived(account?.windows.filter((w) => w.usedPct !== null && w.id !== account.limit?.windowId) ?? []);
  const lapsed = $derived(account?.stale === true && account.staleReason === "sign_in_lapsed");
  const error = $derived(usage.failures[id] ? i18n.t("limits.readFailed") : lapsed ? null : account?.failure);
  const renewal = $derived(account?.renewal ?? null);
  // An out account that only Try again can check (no quiet read): "Check now" would only say
  // "unsupported", so Try again takes its place.
  const tryInstead = $derived(account?.limit?.state === "out" && (account.probeSupported === false || account.limit.canAutoCheck === false));
  const tried = $derived.by(() => {
    const r = usage.tried[id];
    if (r === "back") return i18n.t("limits.triedBack");
    if (r === "still_out") return i18n.t("limits.triedStillOut");
    if (r === "too_soon") return i18n.t("limits.triedTooSoon");
    if (r === "failed") return i18n.t("limits.triedFailed");
    return null;
  });
  const renewalDate = $derived(renewal ? new Date(renewal.at).toLocaleDateString() : "");
</script>

<div class="space-y-1 text-xs text-muted">
  {#if account}<LimitBar limit={account.limit} />{/if}
  {#each windows as w (w.id)}
    <p>{i18n.t("limits.left", {window: w.label, percent: Math.round(100 - (w.usedPct ?? 0))})}
      · {w.resetsAt ? i18n.t("limits.reset", {time: new Date(w.resetsAt).toLocaleString()}) : i18n.t("limits.noReset")}</p>
  {/each}
  {#if renewal}
    <p data-testid="plan-renewal">{renewal.kind === "active_until"
      ? i18n.t("limits.activeUntil", {date: renewalDate})
      : renewal.estimated ? i18n.t("limits.renewsEstimated", {date: renewalDate}) : i18n.t("limits.renews", {date: renewalDate})}</p>
  {/if}
  {#if lapsed}<p class="text-faint" role="status" data-testid="limits-stale-lapsed">{i18n.t("limits.staleLapsed")}</p>{/if}
  {#if error}<p class="text-warn" role="status">{error}</p>
  {:else if account?.reason === "auth_required"}<p>{i18n.t("limits.auth")}</p>
  {:else if account?.reason === "unsupported"}
    <p>{i18n.t("limits.unsupported")}</p>
  {/if}
  <div class="flex items-center gap-2">
    <span>{account?.checkedAt ? i18n.t("limits.checked", {time: new Date(account.checkedAt).toLocaleString()}) : i18n.t("limits.pending")}</span>
    {#if tryInstead}
      <!-- No quiet read to check with: Try again asks the account itself (one small request). -->
      <button type="button" class="btn btn-sm" data-testid="limits-try-again" disabled={disabled || account?.checkEnabled === false || usage.trying[id]} onclick={() => void usage.tryAgain(id)}>
        {i18n.t(usage.trying[id] ? "limits.trying" : "limits.tryAgain")}
      </button>
    {:else}
      <button type="button" class="btn btn-sm" disabled={disabled || account?.checkEnabled === false || usage.checking[id]} onclick={() => void usage.checkAccount(id)}>
        {i18n.t(usage.checking[id] ? "limits.checking" : "limits.check")}
      </button>
    {/if}
  </div>
  {#if tried}<p role="status" data-testid="limits-tried">{tried}</p>{/if}
</div>
