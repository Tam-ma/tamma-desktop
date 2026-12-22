<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import { usage } from "../../stores/usage.svelte";
  import { CLAUDE_USAGE_SETTINGS_URL, isClaudeProvider } from "../../usage/claude-limits";
  import { cannotRunReason } from "../settings/providers/providerStatus";
  import GroupLimits from "./GroupLimits.svelte";
  import LimitBar from "./LimitBar.svelte";
  import TryAgainButton from "./TryAgainButton.svelte";

  let { id, disabled = false }: { id: string; disabled?: boolean } = $props();
  const account = $derived(usage.accounts.find((a) => a.id === id));
  // The bar already shows the binding account-wide window; list the others under it, and always
  // show every model-scoped window with its model-specific label. Windows shared by a model group
  // get a bar each, by group.
  const windows = $derived(
    account?.windows.filter(
      (w): w is typeof w & { usedPct: number } =>
        w.group == null &&
        w.usedPct !== null &&
        (w.modelScope != null || w.id !== account.limit?.windowId),
    ) ?? [],
  );
  const grouped = $derived(account?.windows.filter((w) => w.group != null) ?? []);
  const lapsed = $derived(account?.stale === true && account.staleReason === "sign_in_lapsed");
  const error = $derived(usage.failures[id] ? i18n.t("limits.readFailed") : lapsed ? null : account?.failure);
  const renewal = $derived(account?.renewal ?? null);
  // An out account that only Try again can check (no quiet read): "Check now" would only say
  // "unsupported", so Try again takes its place.
  const tryInstead = $derived(account?.limit?.state === "out" && (account.probeSupported === false || account.limit.canAutoCheck === false));
  const claudeExhausted = $derived(
    Boolean(
      account &&
        isClaudeProvider(account.provider) &&
        (account.limit?.state === "out" ||
          account.hardBlock != null ||
          (account.rejectedWindows ?? []).some((r) => r.resetsAt === null || r.resetsAt > Date.now()) ||
          account.windows.some((w) => w.modelScope != null && w.usedPct !== null && w.usedPct >= 100)),
    ),
  );

</script>

<div class="space-y-1 text-xs text-muted">
  {#if account}<LimitBar limit={account.limit} />{/if}
  {#if grouped.length}<GroupLimits windows={grouped} />{/if}
  {#each windows as w (w.id)}
    {#if w.modelScope}
      <p data-testid="account-model-limit">
        {w.resetsAt
          ? i18n.t("limits.modelUsedResets", {
              window: w.label,
              percent: Math.round(w.usedPct),
              time: new Date(w.resetsAt).toLocaleString(),
            })
          : i18n.t("limits.modelUsed", { window: w.label, percent: Math.round(w.usedPct) })}
      </p>
    {:else}
      <p>{i18n.t("limits.left", {window: w.label, percent: Math.round(100 - w.usedPct)})}
        · {w.resetsAt ? i18n.t("limits.reset", {time: new Date(w.resetsAt).toLocaleString()}) : i18n.t("limits.noReset")}</p>
    {/if}
  {/each}
  {#if claudeExhausted}
    <p>
      <a
        href={CLAUDE_USAGE_SETTINGS_URL}
        target="_blank"
        rel="noopener noreferrer"
        class="underline hover:text-fg"
        data-testid="account-claude-usage-link"
      >{i18n.t("limits.claudeUsageLink")}</a>
    </p>
  {/if}
  {#if renewal}
    {@const renewalDate = new Date(renewal.at).toLocaleDateString()}
    <p data-testid="plan-renewal">{renewal.kind === "active_until"
      ? i18n.t("limits.activeUntil", {date: renewalDate})
      : renewal.estimated ? i18n.t("limits.renewsEstimated", {date: renewalDate}) : i18n.t("limits.renews", {date: renewalDate})}</p>
  {/if}
  {#if lapsed}<p class="text-faint" role="status" data-testid="limits-stale-lapsed">{i18n.t("limits.staleLapsed")}</p>{/if}
  {#if account?.reason === "cannot_run"}<p class="text-warn" role="status" data-testid="limits-cannot-run">{cannotRunReason(account.code)}</p>
  {:else if error}<p class="text-warn" role="status">{error}</p>
  {:else if account?.reason === "auth_required"}<p>{i18n.t("limits.auth")}</p>
  {:else if account?.reason === "unsupported"}
    <p>{i18n.t("limits.unsupported")}</p>
  {/if}
  <div class="flex items-center gap-2">
    <span>{account?.checkedAt ? i18n.t("limits.checked", {time: new Date(account.checkedAt).toLocaleString()}) : i18n.t("limits.pending")}</span>
    {#if tryInstead && account}
      <!-- No quiet read to check with: Try again asks in the safest way the account allows. -->
      <TryAgainButton {id} label={account.label} disabled={disabled || account.checkEnabled === false} />
    {:else}
      <button data-testid="account-check-{id}" type="button" class="btn btn-sm" disabled={disabled || account?.checkEnabled === false || usage.checking[id]} onclick={() => void usage.checkAccount(id)}>
        {i18n.t(usage.checking[id] ? "limits.checking" : "limits.check")}
      </button>
    {/if}
  </div>
</div>
