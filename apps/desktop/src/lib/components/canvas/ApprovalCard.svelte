<!--
  Wave 13D Interactive Approval Card: one pending tool request of a live
  provider turn (`provider.turn.events` → `pending_approvals`). The operator
  answers Allow once / Deny through `provider.turn.approval.respond` (decision 15:
  no "Allow for this session"); an unanswered request is denied when its bound
  passes (fail closed), which the card states plainly.

  Edit / MultiEdit / Write / apply_patch requests render a project-relative
  file path and a truncated unified diff preview, keeping raw JSON behind
  "Details" so absolute worktree paths never clutter the summary.

  A request to run a command without the sandbox (`shell.run.unsandboxed`) is its own
  action: its own heading, what turning the sandbox off would allow, that Tamma keeps its
  sandbox on, and a button that says so. It offers nothing to remember.

  A request the daemon can remember carries `remember.shape`: the card shows that value-free
  shape and offers "Always allow this in this project" / "Always refuse this in this project"
  (`allow_always` / `deny_always`). Without it the card offers neither.

  Deny stays one click; "Deny with a reason…" opens a field whose text goes to the agent with
  the denial, up to DENY_REASON_MAX_BYTES (what the daemon accepts and the agent receives in
  full). A command box that overflows its height cap becomes a named, focusable region (so the
  keyboard can scroll it) and "Show every line" lifts the cap.
-->
<script lang="ts">
  import { plainText } from "../../text-entry";
  import { tick } from "svelte";
  import {
    EDIT_PREVIEW_MAX_LINES,
    buildEditApprovalPreview,
    flattenEditPreview,
  } from "../../approvals/edit-preview";
  import { i18n } from "../../i18n/i18n.svelte";
  import type { ApprovalDecisionWire } from "../../ipc/daemon-ops";
  import { daemon } from "../../stores/daemon.svelte";
  import { formatCountdown } from "../../usage/limits";
  import type { NetGrantHost, PendingApproval } from "../../usage/provider-setup";
  import { hostLabel } from "../../settings/net-hosts";
  import Icon from "../primitives/Icon.svelte";
  import { approvalAnchor } from "../../approvals/anchor";

  /**
   * UTF-8 bytes of a deny reason: the daemon refuses more, and the agent receives exactly this
   * much (`tamma_providers::turns::DENY_REASON_MAX_BYTES`). An Arabic letter takes two.
   */
  const DENY_REASON_MAX_BYTES = 2_000;
  const utf8 = new TextEncoder();

  let {
    approval,
    now,
    projectName = null,
    projectRoot = null,
    projectId = null,
    onResolved,
  }: {
    approval: PendingApproval;
    now: number;
    projectName?: string | null;
    projectRoot?: string | null;
    /** The turn's project: "Allow and remember" approves a host for it (H6). */
    projectId?: string | null;
    onResolved?: (decision: ApprovalDecisionWire) => void;
  } = $props();

  const headingId = $props.id();
  let sending = $state<ApprovalDecisionWire | null>(null);
  let error = $state<string | null>(null);
  let collapsed = $state(false);
  let showFullDiff = $state(false);
  let copied = $state(false);
  let denyingWithReason = $state(false);
  let denyReason = $state("");
  let showAllLines = $state(false);
  let commandBox = $state<HTMLPreElement | null>(null);
  /** The capped command box hides part of the command, measured from the rendered box. */
  let clipped = $state(false);
  let reasonOpener = $state<HTMLButtonElement | null>(null);
  let reasonField = $state<HTMLTextAreaElement | null>(null);

  const fullText = $derived(approval.detail || approval.summary);
  const editPreview = $derived(
    buildEditApprovalPreview(approval.toolName, approval.detail, {
      projectName,
      projectRoot,
    }),
  );
  const diffRows = $derived(editPreview ? flattenEditPreview(editPreview) : []);
  const isTruncatedDiff = $derived(diffRows.length > EDIT_PREVIEW_MAX_LINES);
  const visibleDiffRows = $derived(
    showFullDiff || !isTruncatedDiff ? diffRows : diffRows.slice(0, EDIT_PREVIEW_MAX_LINES),
  );
  const isLong = $derived(!editPreview && (fullText.length > 100 || fullText.includes("\n")));
  /** The box scrolls, so it needs a name and a tab stop for the keyboard to scroll it. */
  const scrolls = $derived(clipped && !showAllLines);
  const reasonText = $derived(denyReason.trim());
  const reasonRoom = $derived(DENY_REASON_MAX_BYTES - utf8.encode(reasonText).length);

  $effect(() => {
    const box = commandBox;
    if (!box || showAllLines) return;
    void fullText;
    const measure = () => {
      clipped = box.scrollHeight > box.clientHeight;
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(box);
    return () => observer.disconnect();
  });

  async function openReason(): Promise<void> {
    denyingWithReason = true;
    await tick();
    reasonField?.focus();
  }

  async function closeReason(): Promise<void> {
    denyingWithReason = false;
    denyReason = "";
    await tick();
    reasonOpener?.focus();
  }

  async function copyCommand(): Promise<void> {
    if (!fullText || !navigator.clipboard?.writeText) return;
    try {
      await navigator.clipboard.writeText(fullText);
      copied = true;
      setTimeout(() => {
        copied = false;
      }, 1500);
    } catch {
      // Clipboard may be unavailable in restricted contexts.
    }
  }

  async function respond(decision: ApprovalDecisionWire, reason?: string): Promise<void> {
    sending = decision;
    error = null;
    try {
      await daemon.request("daemon_call", {
        op: {
          op: "provider_approval_respond",
          turn_id: approval.turnId,
          request_id: approval.requestId,
          decision,
          ...(reason ? { reason } : {}),
        },
      });
      onResolved?.(decision);
    } catch {
      error = i18n.t("approval.failed");
    } finally {
      sending = null;
    }
  }

  /** H6: the person approves the host for the project, then allows this request once. */
  async function rememberAndAllow(host: NetGrantHost): Promise<void> {
    if (!projectId) return;
    sending = "allow_once";
    error = null;
    try {
      await daemon.call({
        op: "governance_hosts_grant",
        project_id: projectId,
        kind: "secret",
        host: host.host,
        ...(host.port !== null ? { port: host.port } : {}),
        source_request_id: approval.requestId,
      });
    } catch {
      sending = null;
      error = i18n.t("approval.failed");
      return;
    }
    await respond("allow_once");
  }

  const remaining = $derived(approval.expiresAt === null ? null : approval.expiresAt - now);
  const sandboxOff = $derived(approval.sandboxOff === true);
  const localServer = $derived(approval.localServer === true);
</script>

<div class="my-1.5 rounded-lg border {sandboxOff ? 'border-danger/60' : 'border-warn/50'} bg-surface-2 px-3 py-2 text-xs" role="group" aria-labelledby={headingId} data-approval-anchor={approvalAnchor(approval)} data-testid="approval-card" data-approval-turn={approval.turnId} data-approval-request={approval.requestId} data-approval-action={sandboxOff ? "shell.run.unsandboxed" : localServer ? "net.listen.local" : undefined}>
  <div class="flex items-center gap-1.5">
    <p id={headingId} class="flex min-w-0 flex-1 items-center gap-1.5 font-medium">
      <Icon name="shield" size={13} class="shrink-0 {sandboxOff ? 'text-danger' : 'text-warn'}" />
      {sandboxOff ? i18n.t("approval.sandboxOff.title") : localServer ? i18n.t("approval.localServer.title") : i18n.t("approval.title", { tool: approval.toolName })}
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
  {#if approval.routing}
    {@const agent = approval.routing.role ? `@${approval.routing.role}` : i18n.t("approval.askedBy.agent")}
    <p class="mt-1 text-2xs text-muted" data-testid="approval-asked-by" data-route-rule={approval.routing.rule}>
      {approval.routing.stage ? i18n.t("approval.askedBy", { agent, step: approval.routing.stage }) : i18n.t("approval.askedBy.currentStep", { agent })}
      · {i18n.t(`approval.route.${approval.routing.rule}`)}
    </p>
  {/if}
  {#if editPreview}
    <div class="mt-1.5 overflow-hidden rounded-md border border-line bg-bg" data-testid="approval-edit-preview">
      <div class="flex items-center gap-2 border-b border-line bg-surface px-2.5 py-1.5 text-[11px]">
        <Icon name="fileDiff" size={12} class="shrink-0 text-faint" />
        <span class="min-w-0 flex-1 truncate font-mono font-medium text-fg" data-testid="approval-edit-path" title={editPreview.summaryPath}>
          {editPreview.summaryPath}
        </span>
        {#if editPreview.totalAdditions > 0}
          <span class="font-mono text-ok">+{editPreview.totalAdditions}</span>
        {/if}
        {#if editPreview.totalDeletions > 0}
          <span class="font-mono text-danger">−{editPreview.totalDeletions}</span>
        {/if}
      </div>
      {#if visibleDiffRows.length > 0}
        <div class="max-h-60 overflow-auto py-1 font-mono text-[11px] leading-relaxed select-text" data-testid="approval-edit-diff">
          {#each visibleDiffRows as row (row.id)}
            {#if row.kind === "file"}
              <div class="flex items-center gap-2 border-y border-line bg-surface-2 px-2.5 py-0.5 text-2xs text-fg">
                <span class="min-w-0 flex-1 truncate font-medium">{row.text}</span>
                {#if row.additions}<span class="text-ok">+{row.additions}</span>{/if}
                {#if row.deletions}<span class="text-danger">−{row.deletions}</span>{/if}
              </div>
            {:else if row.kind === "hunk"}
              <div class="truncate bg-info/10 px-2.5 py-0.5 text-info">{row.text}</div>
            {:else}
              <div class="flex px-2.5 {row.kind === 'add' ? 'bg-ok/10 text-fg' : row.kind === 'del' ? 'bg-danger/10 text-fg' : 'text-muted'}">
                <span class="w-4 shrink-0 select-none {row.kind === 'add' ? 'text-ok' : row.kind === 'del' ? 'text-danger' : 'text-faint'}">
                  {row.kind === "add" ? "+" : row.kind === "del" ? "−" : " "}
                </span>
                <span class="min-w-0 flex-1 break-all whitespace-pre-wrap">{row.text}</span>
              </div>
            {/if}
          {/each}
        </div>
      {/if}
      {#if isTruncatedDiff}
        <div class="border-t border-line bg-surface px-2.5 py-1">
          <button
            type="button"
            class="text-2xs font-medium text-accent hover:underline"
            aria-expanded={showFullDiff}
            onclick={() => (showFullDiff = !showFullDiff)}
            data-testid="approval-show-full"
          >
            {showFullDiff ? i18n.t("approval.showLess") : i18n.t("approval.showFullDiff")}
          </button>
        </div>
      {/if}
    </div>
    {#if fullText}
      <details class="mt-1.5 text-2xs text-muted" data-testid="approval-raw-details">
        <summary class="cursor-pointer select-none hover:text-fg" aria-label={i18n.t("approval.details")} data-testid="approval-raw-details-toggle">{i18n.t("approval.details")}</summary>
        <pre class="mt-1 max-h-48 overflow-auto rounded-md border border-line bg-bg px-2.5 py-2 font-mono text-[11px] leading-relaxed whitespace-pre-wrap break-all text-fg select-text" data-testid="approval-raw-json">{fullText}</pre>
      </details>
    {/if}
  {:else if fullText}
    {#if collapsed}
      <p class="mt-1.5 truncate font-mono text-muted" title={approval.summary} data-testid="approval-summary">{approval.summary}</p>
    {:else}
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <pre
        bind:this={commandBox}
        class="mt-1.5 overflow-auto rounded-md border border-line bg-bg px-2.5 py-2 font-mono text-[11px] leading-relaxed whitespace-pre-wrap break-all text-fg select-text focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-accent"
        style:max-height={showAllLines ? null : "12rem"}
        role={scrolls ? "region" : undefined}
        aria-label={scrolls ? i18n.t("approval.commandLabel") : undefined}
        tabindex={scrolls ? 0 : undefined}
        data-testid="approval-detail">{fullText}</pre>
      {#if clipped}
        <button type="button" class="mt-1 text-2xs font-medium text-accent hover:underline" onclick={() => (showAllLines = !showAllLines)} data-testid="approval-all-lines">
          {showAllLines ? i18n.t("approval.showFewerLines") : i18n.t("approval.showAllLines")}
        </button>
      {/if}
    {/if}
  {/if}
  {#if sandboxOff}
    <div class="mt-1.5 space-y-1 rounded-md border border-danger/40 bg-bg px-2.5 py-2 text-fg" data-testid="approval-sandbox-off">
      <p>{i18n.t("approval.sandboxOff.risk")}</p>
      <p class="text-muted">{i18n.t("approval.sandboxOff.kept")}</p>
    </div>
  {/if}
  {#if localServer}
    <div class="mt-1.5 space-y-1 rounded-md border border-warn/40 bg-bg px-2.5 py-2 text-fg" data-testid="approval-local-server">
      <p>{i18n.t("approval.localServer.allows")}</p>
      <p class="text-muted">{i18n.t("approval.localServer.exposure")}</p>
      <p class="text-muted">{i18n.t("approval.localServer.holds")}</p>
    </div>
  {/if}
  {#if approval.checkChanges?.length}
    <div class="mt-1.5 rounded-md border border-warn/40 bg-bg px-2.5 py-2" data-testid="approval-check-changes">
      <p class="text-fg">{i18n.t("approval.checkChanged")}</p>
      <ul class="mt-1 space-y-1">
        {#each approval.checkChanges as change (change.item)}
          <li data-testid="approval-check-change">
            <span class="font-medium">{i18n.t(`approval.checkItem.${change.kind}`, { item: change.item })}</span>
            {#if change.before !== null || change.after !== null}
              <div class="mt-0.5 font-mono text-[11px] leading-relaxed select-text" data-testid="approval-check-diff">
                {#if change.before !== null}
                  <div class="flex bg-danger/10 px-1.5"><span class="w-4 shrink-0 select-none text-danger">−</span><span class="min-w-0 flex-1 break-all whitespace-pre-wrap">{change.before}</span></div>
                {/if}
                {#if change.after !== null}
                  <div class="flex bg-ok/10 px-1.5"><span class="w-4 shrink-0 select-none text-ok">+</span><span class="min-w-0 flex-1 break-all whitespace-pre-wrap">{change.after}</span></div>
                {/if}
              </div>
            {/if}
          </li>
        {/each}
      </ul>
    </div>
  {/if}
  {#if approval.hint}
    <p class="mt-2 text-muted" data-testid="approval-hint">
      Tamma estimated how to handle this request. Run {Math.round(approval.hint.run * 100)}%,
      ask you {Math.round(approval.hint.ask * 100)}%, refuse {Math.round(approval.hint.refuse * 100)}%.
    </p>
  {/if}
  {#if approval.remember}
    <div class="mt-2 rounded-md border border-line bg-bg px-2.5 py-2" data-testid="approval-always">
      <p class="text-muted">{i18n.t("approval.always.shape")}</p>
      <p class="mt-1 font-mono text-[11px] leading-relaxed break-all text-fg select-text" dir="ltr" data-testid="approval-always-shape">{approval.remember.shape}</p>
      <div class="mt-1.5 flex flex-wrap items-center gap-2">
        <button data-testid="approval-allow-always" type="button" class="btn btn-sm" title={i18n.t("approval.always.hint")} disabled={sending !== null || (remaining !== null && remaining <= 0)} onclick={() => void respond("allow_always")}>
          {sending === "allow_always" ? i18n.t("approval.sending") : i18n.t("approval.allowAlways")}
        </button>
        <button data-testid="approval-deny-always" type="button" class="btn btn-sm" title={i18n.t("approval.always.hint")} disabled={sending !== null || (remaining !== null && remaining <= 0)} onclick={() => void respond("deny_always")}>
          {sending === "deny_always" ? i18n.t("approval.sending") : i18n.t("approval.denyAlways")}
        </button>
      </div>
    </div>
  {/if}
  <div class="mt-2 flex flex-wrap items-center gap-2">
    <button data-testid="approval-approve" type="button" class="btn btn-sm btn-primary" disabled={sending !== null || (remaining !== null && remaining <= 0)} onclick={() => void respond("allow_once")}>
      {sending === "allow_once" ? i18n.t("approval.sending") : sandboxOff ? i18n.t("approval.sandboxOff.allow") : localServer ? i18n.t("approval.localServer.allow") : i18n.t("approval.allowOnce")}
    </button>
    {#if projectId && !sandboxOff && !localServer}
      {#each approval.netGrant ?? [] as host (host.host + "/" + host.port)}
        <button data-testid="approval-remember" type="button" class="btn btn-sm" title={i18n.t("approval.rememberHint")} disabled={sending !== null || (remaining !== null && remaining <= 0)} onclick={() => void rememberAndAllow(host)}>
          {i18n.t("approval.remember", { host: hostLabel(host) })}
        </button>
      {/each}
    {/if}
    <button data-testid="approval-deny" type="button" class="btn btn-sm" disabled={sending !== null || (remaining !== null && remaining <= 0)} onclick={() => void respond("deny")}>
      {sending === "deny" && !denyingWithReason ? i18n.t("approval.sending") : i18n.t("approval.deny")}
    </button>
    {#if !denyingWithReason}
      <button bind:this={reasonOpener} data-testid="approval-deny-reason-open" type="button" class="btn btn-sm btn-ghost" disabled={sending !== null || (remaining !== null && remaining <= 0)} onclick={() => void openReason()}>
        {i18n.t("approval.denyWithReason")}
      </button>
    {/if}
    <span class="ml-auto text-2xs text-faint" data-testid="approval-expiry">
      {remaining === null ? i18n.t("approval.failClosed") : i18n.t("approval.expires", { time: formatCountdown(remaining) })}
    </span>
  </div>
  {#if denyingWithReason}
    <form
      class="mt-2 flex flex-col gap-1.5"
      data-testid="approval-deny-reason"
      onsubmit={(e) => {
        e.preventDefault();
        void respond("deny", reasonText);
      }}
    >
      <label class="flex flex-col gap-1 text-muted">
        <span>{i18n.t("approval.denyReasonLabel")}</span>
        <textarea {...plainText} bind:this={reasonField} class="min-h-14 rounded-md border border-line bg-bg px-2.5 py-1.5 text-xs text-fg focus:border-accent focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-accent" aria-describedby="{headingId}-room" aria-invalid={reasonRoom < 0} bind:value={denyReason} data-testid="approval-deny-reason-text"></textarea>
      </label>
      <p id="{headingId}-room" class="text-2xs {reasonRoom < 0 ? 'text-danger' : 'text-faint'}" data-testid="approval-deny-reason-room">
        {reasonRoom < 0 ? i18n.t("approval.denyReasonTooLong", { over: -reasonRoom }) : i18n.t("approval.denyReasonRoom", { left: reasonRoom })}
      </p>
      <div class="flex items-center gap-2">
        <button type="submit" class="btn btn-sm" disabled={sending !== null || !reasonText || reasonRoom < 0 || (remaining !== null && remaining <= 0)} data-testid="approval-deny-send">
          {sending === "deny" ? i18n.t("approval.sending") : i18n.t("approval.denySend")}
        </button>
        <button type="button" class="btn btn-sm btn-ghost" disabled={sending !== null} onclick={() => void closeReason()} data-testid="approval-deny-reason-cancel">
          {i18n.t("approval.denyReasonCancel")}
        </button>
      </div>
    </form>
  {/if}
  {#if error}<p class="mt-1 text-danger" role="alert">{error}</p>{/if}
</div>
