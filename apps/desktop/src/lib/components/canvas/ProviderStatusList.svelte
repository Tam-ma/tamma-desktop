<!--
  No account could take the work: every account, per provider, with why it can't run now and
  when it resets, if known (the hub's per-account list). Provider problems are told in the chat,
  per provider; the status bar's provider health shows the same states.
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import type { MessageKey } from "../../i18n/catalog.en";
  import type { ProviderStatusEntry, ProviderStatusHint } from "../../ipc/types";
  import { formatResetTime } from "../../usage/limits";

  // `hint`: what happens next for a run's note (its Continue or Try again); none for a chat reply.
  let { accounts, hint = null }: { accounts: ProviderStatusEntry[]; hint?: ProviderStatusHint | null } = $props();

  const HINTS: Record<ProviderStatusHint, MessageKey> = {
    stopped: "chat.accounts.hintStopped",
    waiting_auto: "chat.accounts.hintWaitingAuto",
    waiting_manual: "chat.accounts.hintWaitingManual",
  };

  /** Providers in ranking order, each with its accounts. */
  const groups = $derived.by(() => {
    const out: { provider: string; accounts: ProviderStatusEntry[] }[] = [];
    for (const a of accounts) {
      const g = out.find((x) => x.provider === a.provider);
      if (g) g.accounts.push(a);
      else out.push({ provider: a.provider, accounts: [a] });
    }
    return out;
  });

  const STATES = new Set(["sign_in", "unreachable", "model_unavailable", "budget", "off", "near"]);
  const CODES = new Set(["billing_past_due", "subscription_unusable", "claude_code_outdated", "claude_code_managed", "claude_code_no_answer", "claude_code_did_not_ask"]);

  function why(a: ProviderStatusEntry): string {
    if (a.detail) return a.detail;
    if (a.state === "out") return a.resetsAt !== null ? i18n.t("chat.accounts.outUntil", { time: formatResetTime(a.resetsAt) }) : i18n.t("chat.accounts.out");
    if (a.state === "cannot_run") return i18n.t(a.code && CODES.has(a.code) ? (`chat.accounts.${a.code}` as MessageKey) : "chat.accounts.cannot_run");
    if (STATES.has(a.state)) return i18n.t(`chat.accounts.${a.state}` as MessageKey);
    return i18n.t("chat.accounts.unavailable");
  }
</script>

<div class="thread-measure text-prose text-warn" role="status" data-testid="provider-status-list">
  <p>{i18n.t("chat.accounts.title")}</p>
  <ul class="mt-1 list-disc ps-5">
    {#each groups as g (g.provider)}
      <li data-testid="provider-status-{g.provider}">
        <span class="font-medium">{g.provider}</span>:
        {#each g.accounts as a, i (a.accountId)}
          <bdi>{a.name}</bdi>: {why(a)}{i < g.accounts.length - 1 ? "; " : ""}
        {/each}
      </li>
    {/each}
  </ul>
  <p class="mt-1 text-muted">{i18n.t(hint ? HINTS[hint] : "chat.accounts.hint")}</p>
</div>
