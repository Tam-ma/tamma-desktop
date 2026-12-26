<!--
  The status bar's one provider-health control. A green check when every account can take
  work; otherwise a warning with the number of accounts that cannot. It opens a list of every
  account with its exact state (out until a time, needs sign-in, not responding, can't run,
  Tamma's tools hidden by the provider's own plugin or config, nearly used up, ready, off), the recent account switches (this replaces the separate ⇆
  counter), and links to Usage & limits and Provider settings. Provider problems are told by
  the Orchestrator in the chat; this is where to look them up, never a banner.
-->
<script lang="ts">
  import { Popover } from "bits-ui";
  import { i18n } from "../../i18n/i18n.svelte";
  import { daemon } from "../../stores/daemon.svelte";
  import { formatAccountDisplayName } from "../../stores/projection";
  import { ui } from "../../stores/ui.svelte";
  import { usage } from "../../stores/usage.svelte";
  import { formatResetTime } from "../../usage/limits";
  import { NAMED_CODES, healthRows, issueCount, type HealthKind, type HealthRow } from "../../usage/provider-health";
  import Icon, { type IconName } from "../primitives/Icon.svelte";

  let open = $state(false);
  let panel = $state<HTMLElement | null>(null);

  /** Opening re-reads the limits, at most every half minute. */
  const OPEN_READ_MS = 30_000;
  let lastOpenRead = 0;
  function opened(next: boolean): void {
    if (!next || Date.now() - lastOpenRead < OPEN_READ_MS) return;
    lastOpenRead = Date.now();
    void usage.refresh({ force: true });
  }

  const rows = $derived(healthRows(usage.accounts));
  const issues = $derived(issueCount(rows));
  const switches = $derived(daemon.state.failover.slice(-3).reverse());

  const KIND_ICON: Record<HealthKind, IconName> = {
    ok: "checkCircle",
    near: "gauge",
    out: "clock",
    sign_in: "key",
    unreachable: "zap",
    cannot_run: "slash",
    tools_hidden: "eyeOff",
    off: "circleDashed",
  };
  const KIND_TONE: Record<HealthKind, string> = {
    ok: "text-ok",
    near: "text-warn",
    out: "text-danger",
    sign_in: "text-warn",
    unreachable: "text-info",
    cannot_run: "text-danger",
    tools_hidden: "text-warn",
    off: "text-faint",
  };

  function stateText(r: HealthRow): string {
    if (r.kind === "out" && r.resetsAt !== null) return i18n.t("providerHealth.kind.outUntil", { time: formatResetTime(r.resetsAt) });
    if (r.kind === "near" && r.resetsAt !== null) return i18n.t("providerHealth.kind.nearUntil", { time: formatResetTime(r.resetsAt) });
    if (r.kind === "ok" && r.inUse) return i18n.t("providerHealth.kind.inUse");
    if (r.kind === "cannot_run" && r.code && NAMED_CODES.has(r.code)) return i18n.t(`providerHealth.kind.${r.code as "billing_past_due" | "subscription_unusable" | "claude_code_outdated" | "claude_code_managed" | "claude_code_no_answer" | "claude_code_did_not_ask"}`);
    return i18n.t(`providerHealth.kind.${r.kind}`);
  }

  function accountName(id: string): string {
    const a = daemon.state.accounts.find((x) => x.id === id) ?? usage.accounts.find((x) => x.id === id);
    if (!a) return id;
    return formatAccountDisplayName(a.provider, "label" in a ? a.label : a.account) || id;
  }

  /** "{from} → {to}" in the app's language, split so each account name sits in its own bdi. */
  function switchParts(from: string, to: string): { text: string; name: boolean }[] {
    const names: Record<string, string> = { from: accountName(from), to: accountName(to) };
    const template = i18n.t("providerHealth.switch", { from: "\u0000from\u0000", to: "\u0000to\u0000" });
    return template
      .split("\u0000")
      .filter((t) => t !== "")
      .map((t) => (t in names ? { text: names[t]!, name: true } : { text: t, name: false }));
  }

  function time(at: number): string {
    return new Intl.DateTimeFormat(i18n.locale, { hour: "2-digit", minute: "2-digit", hourCycle: "h23" }).format(new Date(at));
  }

  function go(where: "usage" | "settings"): void {
    open = false;
    if (where === "usage") ui.openUsage("limits");
    else ui.showSettings("ai-accounts", "accounts");
  }

  const label = $derived(issues > 0 ? i18n.t("providerHealth.label.issues", { count: issues }) : i18n.t("providerHealth.label.ok"));
</script>

<Popover.Root bind:open onOpenChange={opened}>
  <Popover.Trigger
    class="flex h-6 items-center gap-1 rounded-control px-2 transition-colors hover:bg-hover hover:text-fg data-[state=open]:bg-active {issues > 0 ? 'text-warn' : 'text-ok'}"
    aria-label={label}
    title={label}
    data-testid="provider-health"
    data-issues={issues}
  >
    {#if issues > 0}
      <Icon name="alert" size={13} /><span class="font-mono font-medium tabular-nums" data-testid="provider-health-count">{issues}</span>
    {:else}
      <Icon name="checkCircle" size={13} />
    {/if}
  </Popover.Trigger>
  <Popover.Portal>
    <!-- The panel takes focus (not its first link), so Tab walks the links and Escape closes. -->
    <Popover.Content
      bind:ref={panel}
      side="top"
      sideOffset={8}
      align="start"
      class="z-50 w-[22rem] max-w-[calc(100vw-1rem)] pop-surface p-0 text-xs outline-none"
      tabindex={-1}
      aria-label={i18n.t("providerHealth.title")}
      onOpenAutoFocus={(e) => {
        e.preventDefault();
        panel?.focus();
      }}
      data-testid="provider-health-popover"
    >
      <div class="flex items-baseline justify-between gap-3 px-3.5 pt-3 pb-2">
        <span class="text-sm font-semibold">{i18n.t("providerHealth.title")}</span>
        <span class={issues > 0 ? "text-warn" : "text-ok"} data-testid="provider-health-summary">
          {issues > 0 ? i18n.t("providerHealth.summary.issues", { count: issues }) : i18n.t("providerHealth.summary.ok", { count: rows.length })}
        </span>
      </div>
      {#if rows.length === 0}
        <p class="px-3.5 pb-3 text-muted">{i18n.t("providerHealth.empty")}</p>
      {:else}
        <ul class="max-h-72 overflow-y-auto border-t border-line px-1.5 py-1" data-testid="provider-health-list">
          {#each rows as r (r.id)}
            <li
              class="flex flex-wrap items-center gap-x-2.5 gap-y-0.5 rounded-control px-2 py-1.5"
              aria-describedby={r.kind === "tools_hidden" ? `provider-health-hint-${r.id}` : undefined}
              data-testid="provider-health-row"
              data-account={r.id}
              data-kind={r.kind}
            >
              <Icon name={KIND_ICON[r.kind]} size={14} class="shrink-0 {KIND_TONE[r.kind]}" />
              <span class="min-w-0 flex-1 truncate font-medium text-fg" dir="auto">{r.name}</span>
              <span class="shrink-0 {r.kind === 'ok' ? 'text-muted' : KIND_TONE[r.kind]}" data-testid="provider-health-state">{stateText(r)}</span>
              {#if r.kind === "tools_hidden"}
                <!-- What to check, in reach of every reader (not only a hover title). -->
                <p id={`provider-health-hint-${r.id}`} class="basis-full ps-6 text-2xs leading-snug text-muted" data-testid="provider-health-hint">
                  {i18n.t("providerHealth.toolsHiddenHint")}
                </p>
              {/if}
            </li>
          {/each}
        </ul>
      {/if}
      {#if switches.length > 0}
        <div class="border-t border-line px-3.5 py-2" data-testid="provider-health-switches">
          <p class="mb-1 flex items-center gap-1.5 text-2xs font-medium tracking-wide text-faint uppercase"><Icon name="swap" size={12} />{i18n.t("providerHealth.switches")}</p>
          <ul class="space-y-0.5">
            {#each switches as f (f.id)}
              <li class="flex items-center gap-2 text-muted" data-testid="provider-health-switch">
                <!-- The line follows the app's direction; each name keeps its own (an English
                     name in Arabic text, or the reverse). -->
                <span class="min-w-0 flex-1 truncate">
                  {#each switchParts(f.from, f.to) as part, i (i)}
                    {#if part.name}<bdi data-testid="provider-health-switch-name">{part.text}</bdi>{:else}{part.text}{/if}
                  {/each}
                </span>
                <span class="shrink-0 text-faint">{i18n.t(`providerHealth.reason.${f.reason}`)} · {time(f.at)}</span>
              </li>
            {/each}
          </ul>
        </div>
      {/if}
      <div class="flex items-center gap-1 border-t border-line px-2 py-1.5">
        <button type="button" class="btn btn-sm btn-ghost" onclick={() => go("usage")} data-testid="provider-health-usage"><Icon name="usage" size={13} />{i18n.t("providerHealth.openUsage")}</button>
        <button type="button" class="btn btn-sm btn-ghost" onclick={() => go("settings")} data-testid="provider-health-settings"><Icon name="settings" size={13} />{i18n.t("providerHealth.openSettings")}</button>
      </div>
    </Popover.Content>
  </Popover.Portal>
</Popover.Root>
