<!--
  Wave 13D Interactive Approval Card: one pending tool request of a live
  provider turn (`provider.turn.events` → `pending_approvals`). The operator
  answers Allow once / Allow for this session / Deny through
  `provider.turn.approval.respond`; an unanswered request is denied by tammad
  when its bound passes (fail closed), which the card states plainly.
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import type { ApprovalDecisionWire } from "../../ipc/daemon-ops";
  import { daemon } from "../../stores/daemon.svelte";
  import { formatCountdown } from "../../usage/limits";
  import type { PendingApproval } from "../../usage/provider-setup";
  import Icon from "../primitives/Icon.svelte";

  let {
    approval,
    now,
    onResolved,
  }: { approval: PendingApproval; now: number; onResolved?: (decision: ApprovalDecisionWire) => void } = $props();

  const headingId = $props.id();
  let sending = $state<ApprovalDecisionWire | null>(null);
  let error = $state<string | null>(null);
  let collapsed = $state(false);
  let copied = $state(false);

  const fullText = $derived(approval.detail || approval.summary);
  const isLong = $derived(fullText.length > 100 || fullText.includes("\n"));

  async function copyCommand(): Promise<void> {
    if (!fullText) return;
    try {
      await navigator.clipboard?.writeText(fullText);
      copied = true;
      setTimeout(() => {
        copied = false;
      }, 1500);
    } catch {
      // Clipboard may be unavailable in restricted contexts.
    }
  }

  async function respond(decision: ApprovalDecisionWire): Promise<void> {
    sending = decision;
    error = null;
    try {
      await daemon.request("daemon_call", {
        op: { op: "provider_approval_respond", turn_id: approval.turnId, request_id: approval.requestId, decision },
      });
      onResolved?.(decision);
    } catch {
      error = i18n.t("approval.failed");
    } finally {
      sending = null;
    }
  }

  const remaining = $derived(approval.expiresAt === null ? null : approval.expiresAt - now);
</script>

<div class="my-1.5 rounded-lg border border-warn/50 bg-surface-2 px-3 py-2 text-xs" role="group" aria-labelledby={headingId} data-testid="approval-card" data-approval-turn={approval.turnId} data-approval-request={approval.requestId}>
  <div class="flex items-center gap-1.5">
    <p id={headingId} class="flex min-w-0 flex-1 items-center gap-1.5 font-medium">
      <Icon name="shield" size={13} class="shrink-0 text-warn" />
      {i18n.t("approval.title", { tool: approval.toolName })}
    </p>
    {#if fullText}
      <button type="button" class="btn btn-sm btn-ghost !h-6 !px-2 text-2xs" onclick={() => void copyCommand()} data-testid="approval-copy">
        {copied ? i18n.t("approval.copied") : i18n.t("approval.copy")}
      </button>
    {/if}
    {#if isLong}
      <button type="button" class="btn btn-sm btn-ghost !h-6 !px-2 text-2xs" aria-expanded={!collapsed} onclick={() => (collapsed = !collapsed)} data-testid="approval-toggle">
        {collapsed ? i18n.t("approval.showFull") : i18n.t("approval.collapse")}
      </button>
    {/if}
  </div>
  {#if fullText}
    {#if collapsed}
      <p class="mt-1.5 truncate font-mono text-muted" title={approval.summary} data-testid="approval-summary">{approval.summary}</p>
    {:else}
      <pre class="mt-1.5 max-h-48 overflow-auto rounded-md border border-line bg-bg px-2.5 py-2 font-mono text-[11px] leading-relaxed whitespace-pre-wrap break-all text-fg select-text" data-testid="approval-detail">{fullText}</pre>
    {/if}
  {/if}
  {#if approval.hint}
    <p class="mt-2 text-muted" data-testid="approval-hint">
      Tamma estimated how to handle this request. Run {Math.round(approval.hint.run * 100)}%,
      ask you {Math.round(approval.hint.ask * 100)}%, refuse {Math.round(approval.hint.refuse * 100)}%.
    </p>
  {/if}
  <div class="mt-2 flex flex-wrap items-center gap-2">
    <button type="button" class="btn btn-sm btn-primary" disabled={sending !== null || (remaining !== null && remaining <= 0)} onclick={() => void respond("allow_once")}>
      {sending === "allow_once" ? i18n.t("approval.sending") : i18n.t("approval.allowOnce")}
    </button>
    <button type="button" class="btn btn-sm" disabled={sending !== null || (remaining !== null && remaining <= 0)} onclick={() => void respond("allow_session")}>
      {sending === "allow_session" ? i18n.t("approval.sending") : i18n.t("approval.allowSession")}
    </button>
    <button type="button" class="btn btn-sm" disabled={sending !== null || (remaining !== null && remaining <= 0)} onclick={() => void respond("deny")}>
      {sending === "deny" ? i18n.t("approval.sending") : i18n.t("approval.deny")}
    </button>
    <span class="ml-auto text-2xs text-faint" data-testid="approval-expiry">
      {remaining === null ? i18n.t("approval.failClosed") : i18n.t("approval.expires", { time: formatCountdown(remaining) })}
    </span>
  </div>
  {#if error}<p class="mt-1 text-danger" role="alert">{error}</p>{/if}
</div>
