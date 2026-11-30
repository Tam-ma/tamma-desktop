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

  let sending = $state<ApprovalDecisionWire | null>(null);
  let error = $state<string | null>(null);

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

<div class="my-1.5 rounded-lg border border-warn/50 bg-surface-2 px-3 py-2 text-xs" role="group" aria-labelledby="approval-{approval.requestId}" data-testid="approval-card">
  <p id="approval-{approval.requestId}" class="flex items-center gap-1.5 font-medium">
    <Icon name="shield" size={13} class="shrink-0 text-warn" />
    {i18n.t("approval.title", { tool: approval.toolName })}
  </p>
  {#if approval.summary}<p class="mt-1 truncate font-mono text-muted" title={approval.summary}>{approval.summary}</p>{/if}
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
    <span class="ml-auto text-[11px] text-faint" data-testid="approval-expiry">
      {remaining === null ? i18n.t("approval.failClosed") : i18n.t("approval.expires", { time: formatCountdown(remaining) })}
    </span>
  </div>
  {#if error}<p class="mt-1 text-danger" role="alert">{error}</p>{/if}
</div>
