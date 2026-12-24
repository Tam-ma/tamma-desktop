<!--
  Account details: plan, auth profile, environment, every window's reset time,
  banked reset credits ("Use reset" redeems one through tammad) and the guided
  Account Connection (setup check, official sign-in, model refresh).
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import { Dialog } from "bits-ui";
  import type { MessageKey } from "../../i18n/i18n.svelte";
  import { formatAgo, formatCountdown, type LimitAccount } from "../../usage/limits";
  import { providerLabel } from "../../usage/model";
  import { usage } from "../../stores/usage.svelte";
  import Icon from "../primitives/Icon.svelte";
  import ProviderSetup from "./ProviderSetup.svelte";

  let { account, now, onClose }: { account: LimitAccount | null; now: number; onClose: () => void } = $props();
  const STATE_KEY: Record<string, MessageKey> = { active: "switcher.state.active", standby: "switcher.state.standby", exhausted: "switcher.state.exhausted", cooldown: "switcher.state.cooldown" };
  const statusLabel = (status: string) => (STATE_KEY[status] ? i18n.t(STATE_KEY[status]) : status);
  let busy = $state<string | null>(null);
  let error = $state<string | null>(null);

  async function useReset(creditId: string, windowId: string | null): Promise<void> {
    if (!account) return;
    busy = creditId;
    error = null;
    try {
      await usage.redeem(account.id, creditId, windowId);
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      busy = null;
    }
  }
</script>

<Dialog.Root open={account !== null} onOpenChange={(o) => !o && onClose()}>
  <Dialog.Portal>
    <Dialog.Overlay class="fixed inset-0 z-40 bg-scrim" />
    <Dialog.Content class="fixed top-0 end-0 z-50 flex h-full w-[360px] max-w-[92vw] flex-col border-s border-line bg-pop shadow-pop" data-testid="account-drawer">
      {#if account}
        <div class="flex items-center gap-2 border-b border-line px-4 py-3">
          <Dialog.Title class="min-w-0 flex-1">
            <span class="block text-2xs text-faint">{providerLabel(account.provider)}</span>
            <span class="block truncate text-sm font-semibold">{account.label}</span>
          </Dialog.Title>
          <Dialog.Close class="icon-btn" aria-label={i18n.t("limits.account.close")}><Icon name="x" size={15} /></Dialog.Close>
        </div>
        <div class="min-h-0 flex-1 overflow-y-auto px-4 py-3 text-[13px]">
          <dl class="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1.5">
            <dt class="text-faint">{i18n.t("limits.account.plan")}</dt><dd>{account.plan}</dd>
            <dt class="text-faint">{i18n.t("limits.account.signedInVia")}</dt><dd><bdi>{account.authProfile}</bdi></dd>
            <dt class="text-faint">{i18n.t("limits.account.environment")}</dt><dd><bdi>{account.environment}</bdi></dd>
            <dt class="text-faint">{i18n.t("common.status")}</dt><dd>{statusLabel(account.status)}{#if account.stale}{" · "}{i18n.t("limits.stale")}{/if}</dd>
            <dt class="text-faint">{i18n.t("limits.account.checked")}</dt><dd>{account.checkedAt ? formatAgo(now - account.checkedAt) : i18n.t("common.never")}</dd>
          </dl>
          <h4 class="eyebrow mt-4 mb-1.5">{i18n.t("limits.account.windows")}</h4>
          <ul class="flex flex-col gap-1">
            {#each account.windows as w (w.id)}
              <li class="flex items-center gap-2 rounded-md bg-surface-2 px-2 py-1.5">
                <span class="min-w-0 flex-1 truncate">{w.label}</span>
                <span class="tabular-nums">{w.usedPct === null ? i18n.t("common.unknown") : i18n.t("limits.left", { percent: i18n.percent(Math.round(100 - w.usedPct) / 100) })}</span>
                <span class="w-24 text-end text-2xs text-faint">{w.resetsAt ? i18n.t("limits.account.resetsIn", { duration: formatCountdown(w.resetsAt - now) }) : i18n.t("limits.account.noReset")}</span>
              </li>
            {/each}
          </ul>
          <h4 class="eyebrow mt-4 mb-1.5 flex items-center gap-1.5"><Icon name="ticket" size={13} />{i18n.t("limits.credits")}</h4>
          {#if account.credits.length === 0}
            <p class="text-faint">{i18n.t("limits.credits.empty")}</p>
          {:else}
            <ul class="flex flex-col gap-1">
              {#each account.credits as c (c.id)}
                <li class="flex items-center gap-2 rounded-md border border-line px-2 py-1.5">
                  <span class="min-w-0 flex-1 truncate">{c.expiresAt ? i18n.t("limits.credits.expires", { label: c.label, duration: formatCountdown(c.expiresAt - now) }) : c.label}</span>
                  <button type="button" class="btn btn-sm" disabled={busy !== null} onclick={() => void useReset(c.id, c.windowId)}>{busy === c.id ? i18n.t("limits.credits.using") : i18n.t("limits.credits.use")}</button>
                </li>
              {/each}
            </ul>
          {/if}
          {#if error}<p class="mt-2 text-danger" role="alert">{error}</p>{/if}
          <div class="mt-4">
            {#key account.id}<ProviderSetup instanceId={account.id} />{/key}
          </div>
        </div>
      {/if}
    </Dialog.Content>
  </Dialog.Portal>
</Dialog.Root>
