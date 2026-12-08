<!--
  Account details: plan, auth profile, environment, every window's reset time,
  banked reset credits ("Use reset" redeems one through tammad) and the guided
  Account Connection (setup check, official sign-in, model refresh).
-->
<script lang="ts">
  import { Dialog } from "bits-ui";
  import { i18n } from "../../i18n/i18n.svelte";
  import { formatCountdown, formatElapsed, type LimitAccount } from "../../usage/limits";
  import { providerLabel } from "../../usage/model";
  import { usage } from "../../stores/usage.svelte";
  import Icon from "../primitives/Icon.svelte";
  import ProviderSetup from "./ProviderSetup.svelte";

  let { account, now, onClose }: { account: LimitAccount | null; now: number; onClose: () => void } = $props();
  let busy = $state<string | null>(null);
  // A failed reset belongs to the account that asked for it: another account's drawer never shows it.
  let failure = $state<{ accountId: string; message: string } | null>(null);
  const error = $derived(account && failure?.accountId === account.id ? failure.message : null);
  // Closing the drawer (by the person or from code) or switching accounts starts a new showing:
  // the old error and busy state are dropped, and a reset still in flight from an earlier showing
  // (even of the same account, closed and reopened) neither shows its error nor clears `busy`.
  const shownId = $derived(account?.id ?? null);
  let showing = 0;
  $effect(() => {
    void shownId;
    showing += 1;
    failure = null;
    busy = null;
  });

  async function useReset(creditId: string, windowId: string | null): Promise<void> {
    if (!account) return;
    const accountId = account.id;
    const generation = showing;
    busy = creditId;
    failure = null;
    try {
      await usage.redeem(accountId, creditId, windowId);
    } catch (e) {
      if (showing === generation) failure = { accountId, message: e instanceof Error ? e.message : String(e) };
    } finally {
      if (showing === generation) busy = null;
    }
  }
</script>

<Dialog.Root open={account !== null} onOpenChange={(o) => { if (!o) { failure = null; onClose(); } }}>
  <Dialog.Portal>
    <Dialog.Overlay class="fixed inset-0 z-40 bg-scrim" />
    <Dialog.Content class="fixed top-0 right-0 z-50 flex h-full w-[360px] max-w-[92vw] flex-col border-l border-line bg-pop shadow-pop" data-testid="account-drawer">
      {#if account}
        <div class="flex items-center gap-2 border-b border-line px-4 py-3">
          <Dialog.Title class="min-w-0 flex-1">
            <span class="block text-2xs text-faint">{providerLabel(account.provider)}</span>
            <span class="block truncate text-sm font-semibold">{account.label}</span>
          </Dialog.Title>
          <Dialog.Close class="icon-btn" aria-label="Close account details"><Icon name="x" size={15} /></Dialog.Close>
        </div>
        <div class="min-h-0 flex-1 overflow-y-auto px-4 py-3 text-[13px]">
          <dl class="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1.5">
            <dt class="text-faint">Plan</dt><dd>{account.plan}</dd>
            <dt class="text-faint">Signed in via</dt><dd>{account.authProfile}</dd>
            <dt class="text-faint">Environment</dt><dd>{account.environment}</dd>
            <dt class="text-faint">Status</dt><dd>{account.status}{account.stale ? " · stale" : ""}</dd>
            <dt class="text-faint">Checked</dt><dd>{#if account.checkedAt}{@const elapsed = formatElapsed(now - account.checkedAt)}{elapsed ? i18n.t("usage.ago", { time: elapsed }) : i18n.t("usage.justNow")}{:else}never{/if}</dd>
          </dl>
          <h4 class="eyebrow mt-4 mb-1.5">Windows</h4>
          <ul class="flex flex-col gap-1">
            {#each account.windows as w (w.id)}
              <li class="flex items-center gap-2 rounded-md bg-surface-2 px-2 py-1.5">
                <span class="min-w-0 flex-1 truncate">{w.label}</span>
                <span class="tabular-nums">{w.usedPct === null ? "unknown" : `${Math.round(100 - w.usedPct)}% left`}</span>
                <span class="w-24 text-right text-2xs text-faint">{w.resetsAt ? `resets in ${formatCountdown(w.resetsAt - now)}` : "no reset time"}</span>
              </li>
            {/each}
          </ul>
          <h4 class="eyebrow mt-4 mb-1.5 flex items-center gap-1.5"><Icon name="ticket" size={13} />Banked reset credits</h4>
          {#if account.credits.length === 0}
            <p class="text-faint">No banked resets on this account.</p>
          {:else}
            <ul class="flex flex-col gap-1">
              {#each account.credits as c (c.id)}
                <li class="flex items-center gap-2 rounded-md border border-line px-2 py-1.5">
                  <span class="min-w-0 flex-1 truncate">{c.label}{c.expiresAt ? ` · expires in ${formatCountdown(c.expiresAt - now)}` : ""}</span>
                  <button type="button" class="btn btn-sm" disabled={busy !== null} onclick={() => void useReset(c.id, c.windowId)}>{busy === c.id ? "Using…" : "Use reset"}</button>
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
