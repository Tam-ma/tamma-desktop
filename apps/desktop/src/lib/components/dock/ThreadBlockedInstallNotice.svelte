<!--
  Standalone thread notice when a managed worktree's sandboxed dependency install failed because
  Tamma's per-install proxy blocked one or more sites (TAM-174). Reads hostnames strictly from
  local `worktree.list` (never events), persists across restarts via `registry.json`, keeps
  "Not now" across thread switches in `ui` until restart or site changes, requires ticking each
  site before allowing, and delegates saving + retrying to `worktree.deps_retry`.
-->
<script lang="ts">
  import { untrack } from "svelte";
  import { i18n, type MessageKey } from "../../i18n/i18n.svelte";
  import { normalizeWorktrees, type WorktreeView } from "../../inspect/pr";
  import { toTransportError } from "../../ipc/transport";
  import type { BlockedInstallHostEntry, BlockedInstallReason } from "../../ipc/types";
  import { formatInstallHost } from "../../settings/install-hosts";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";

  let {
    threadId = null,
    projectId = null,
    excludeThreadIds = [],
  }: {
    threadId?: string | null;
    projectId?: string | null;
    excludeThreadIds?: readonly string[];
  } = $props();

  const BLOCKED_HOST_REASON_KEY: Record<BlockedInstallReason, MessageKey> = {
    host_not_allowed: "installHosts.blocked.reason.hostNotAllowed",
    port_not_allowed: "installHosts.blocked.reason.portNotAllowed",
    plain_http_not_allowed: "installHosts.blocked.reason.plainHttpNotAllowed",
    private_address: "installHosts.blocked.reason.privateAddress",
    unallowable_address: "installHosts.blocked.reason.unallowableAddress",
    tamma_port: "installHosts.blocked.reason.tammaPort",
  };

  let allWorktrees = $state<WorktreeView[]>([]);
  let selectedByKey = $state<Record<string, boolean>>({});
  let lastSigByWorktree = $state<Record<string, string>>({});
  let busyId = $state<string | null>(null);
  let errorByWorktree = $state<Record<string, string>>({});
  let loadSeq = 0;

  function hostsSignature(hosts: readonly BlockedInstallHostEntry[]): string {
    return hosts
      .map((h) => `${h.host}:${h.port}:${h.reason}`)
      .sort()
      .join(",");
  }

  function dismissKey(wt: WorktreeView): string {
    return `${wt.id}:${hostsSignature(wt.deps?.blockedHosts ?? [])}`;
  }

  function hostCheckKey(wtId: string, entry: BlockedInstallHostEntry): string {
    return `${wtId}\0${entry.host}:${entry.port}`;
  }

  function selectedAllowHosts(wt: WorktreeView): { host: string; port: number }[] {
    return (wt.deps?.blockedHosts ?? [])
      .filter((h) => h.canAllow && selectedByKey[hostCheckKey(wt.id, h)] === true)
      .map((h) => ({ host: h.host, port: h.port }));
  }

  function retryErrorMessage(err: unknown): string {
    const t = toTransportError(err);
    const details = t.details ?? {};
    const hostsSaved = details["hosts_saved"] === true;
    const actionId = typeof details["action_id"] === "string" ? details["action_id"] : "";
    let base: string;
    switch (t.code) {
      case "DEPS.APPROVAL_REQUIRED":
        base =
          actionId === "deps.install.scripts" || actionId === "deps.change"
            ? i18n.t("installHosts.threadBlocked.error.scriptsApproval")
            : i18n.t("installHosts.threadBlocked.error.dialLow");
        break;
      case "DEPS.NO_SANDBOX":
        base = i18n.t("installHosts.threadBlocked.error.noSandbox");
        break;
      case "DEPS.ALREADY_RUNNING":
        base = i18n.t("installHosts.threadBlocked.error.alreadyRunning");
        break;
      case "DEPS.WORKTREE_NOT_FOUND":
        base = i18n.t("installHosts.threadBlocked.error.worktreeGone");
        break;
      case "DEPS.NO_PROJECT":
        base = i18n.t("installHosts.threadBlocked.error.noProject");
        break;
      case "DEPS.WORKFLOW_OWNED":
        base = i18n.t("installHosts.threadBlocked.error.workflowOwned");
        break;
      case "DEPS.HOST_NOT_BLOCKED":
      case "DEPS.HOST_NOT_ALLOWABLE":
        base = i18n.t("installHosts.threadBlocked.error.notAllowable");
        break;
      case "DEPS.HOST_SAVE_FAILED":
        base = i18n.t("installHosts.threadBlocked.error.saveFailed");
        break;
      case "DEPS.START_FAILED":
        base = i18n.t("installHosts.threadBlocked.error.startFailed");
        break;
      default:
        base = i18n.t("installHosts.threadBlocked.error.generic");
        break;
    }
    if (!hostsSaved) return base;
    const savedNote =
      t.code === "DEPS.HOST_SAVE_FAILED"
        ? i18n.t("installHosts.threadBlocked.error.hostsPartiallySaved")
        : i18n.t("installHosts.threadBlocked.error.hostsSaved");
    return `${base} ${savedNote}`;
  }

  async function refresh(): Promise<void> {
    if (daemon.connection.phase !== "connected") return;
    const seq = ++loadSeq;
    try {
      const raw = await daemon.request("daemon_call", { op: { op: "worktree_list" } });
      if (seq !== loadSeq) return;
      const next = normalizeWorktrees(raw);
      // Reset ticked checkboxes ONLY when a worktree's blocked site list actually changes.
      const nextSigs: Record<string, string> = {};
      let nextSelected: Record<string, boolean> | null = null;
      for (const wt of next) {
        const sig = hostsSignature(wt.deps?.blockedHosts ?? []);
        nextSigs[wt.id] = sig;
        if (lastSigByWorktree[wt.id] !== undefined && lastSigByWorktree[wt.id] !== sig) {
          nextSelected ??= { ...selectedByKey };
          for (const k of Object.keys(nextSelected)) {
            if (k.startsWith(`${wt.id}\0`)) delete nextSelected[k];
          }
        }
      }
      lastSigByWorktree = nextSigs;
      if (nextSelected) selectedByKey = nextSelected;
      allWorktrees = next;
    } catch {
      // Ignore transient/mocked transport errors so threads keep working normally.
    }
  }

  $effect(() => {
    const connected = daemon.connection.phase === "connected";
    void daemon.state.worktreeSetupRevision;
    void threadId;
    void projectId;
    if (!connected) {
      allWorktrees = [];
      return;
    }
    untrack(() => void refresh());
  });

  const visibleWorktrees = $derived(
    allWorktrees.filter((wt) => {
      if (wt.runId) return false;
      if (!wt.deps || wt.deps.outcome !== "failed" || wt.deps.blockedHosts.length === 0) return false;
      if (threadId) {
        if (wt.threadId !== threadId) return false;
      } else {
        if (!projectId || wt.projectId !== projectId) return false;
        if (wt.threadId && excludeThreadIds.includes(wt.threadId)) return false;
      }
      return !ui.dismissedBlockedInstallKeys[dismissKey(wt)];
    }),
  );

  async function allowAndRetry(wt: WorktreeView): Promise<void> {
    if (busyId || !wt.deps) return;
    const chosen = selectedAllowHosts(wt);
    if (chosen.length === 0) return;
    busyId = wt.id;
    const cleared = { ...errorByWorktree };
    delete cleared[wt.id];
    errorByWorktree = cleared;
    try {
      await daemon.call({
        op: "worktree_deps_retry",
        worktree_id: wt.id,
        allow_hosts: chosen,
      });
      await refresh();
    } catch (e) {
      errorByWorktree = { ...errorByWorktree, [wt.id]: retryErrorMessage(e) };
    } finally {
      busyId = null;
    }
  }

  function dismiss(wt: WorktreeView): void {
    ui.dismissedBlockedInstallKeys = { ...ui.dismissedBlockedInstallKeys, [dismissKey(wt)]: true };
  }
</script>

{#each visibleWorktrees as wt (wt.id)}
  {@const deps = wt.deps!}
  {@const allowable = deps.blockedHosts.filter((h) => h.canAllow)}
  {@const selected = selectedAllowHosts(wt)}
  {@const hasUnallowable = deps.blockedHosts.some((h) => !h.canAllow)}
  {@const wtError = errorByWorktree[wt.id]}
  <div
    class="mx-4 my-2 flex flex-col gap-2 rounded-card border border-warn/40 bg-warn/5 px-3 py-2.5 text-xs"
    role="region"
    aria-label={i18n.t("installHosts.threadBlocked.title")}
    data-testid="thread-blocked-install-notice"
    data-worktree-id={wt.id}
  >
    <p class="font-medium text-fg">{i18n.t("installHosts.threadBlocked.title")}</p>
    <ul class="flex flex-col gap-1.5" data-testid="thread-blocked-install-hosts">
      {#each deps.blockedHosts as entry (`${entry.host}:${entry.port}:${entry.reason}`)}
        {@const key = hostCheckKey(wt.id, entry)}
        {@const checked = entry.canAllow && selectedByKey[key] === true}
        <li class="rounded bg-surface-2 px-2.5 py-1.5" data-testid="thread-blocked-host-row">
          {#if entry.canAllow}
            <label class="flex cursor-pointer items-start gap-2">
              <input
                type="checkbox"
                class="mt-0.5"
                {checked}
                disabled={busyId !== null}
                aria-label={formatInstallHost(entry.host, entry.port)}
                data-testid="thread-blocked-host-toggle"
                onchange={(e) => {
                  selectedByKey = { ...selectedByKey, [key]: e.currentTarget.checked };
                }}
              />
              <span class="min-w-0 flex-1">
                <span class="flex flex-wrap items-center gap-1.5">
                  <code class="font-mono text-xs text-fg" dir="ltr">{formatInstallHost(entry.host, entry.port)}</code>
                  {#if entry.requester}
                    <span class="rounded bg-surface px-1.5 py-0.5 font-mono text-2xs text-muted" dir="ltr">
                      {i18n.t("installHosts.blocked.requestedBy", { requester: entry.requester })}
                    </span>
                  {/if}
                </span>
                <span class="mt-0.5 block text-2xs text-muted">{i18n.t(BLOCKED_HOST_REASON_KEY[entry.reason])}</span>
              </span>
            </label>
          {:else}
            <div class="flex flex-wrap items-center gap-1.5">
              <code class="font-mono text-xs text-fg" dir="ltr">{formatInstallHost(entry.host, entry.port)}</code>
              {#if entry.requester}
                <span class="rounded bg-surface px-1.5 py-0.5 font-mono text-2xs text-muted" dir="ltr">
                  {i18n.t("installHosts.blocked.requestedBy", { requester: entry.requester })}
                </span>
              {/if}
            </div>
            <p class="mt-0.5 text-2xs text-muted">{i18n.t(BLOCKED_HOST_REASON_KEY[entry.reason])}</p>
          {/if}
        </li>
      {/each}
    </ul>

    {#if allowable.length > 0}
      <p class="rounded bg-warn/10 px-2.5 py-1.5 text-2xs leading-relaxed text-warn">
        {i18n.t("installHosts.dataWarning")}
      </p>
    {/if}

    {#if hasUnallowable}
      <p class="text-2xs text-muted" data-testid="thread-blocked-private-note">
        {i18n.t("installHosts.threadBlocked.privateNote")}
      </p>
    {/if}

    {#if deps.upstreamProxyDetected}
      <p class="rounded bg-surface-2 px-2.5 py-1.5 text-2xs leading-relaxed text-muted">
        {i18n.t("installHosts.blocked.upstreamProxyNotice")}
      </p>
    {/if}

    {#if wtError}
      <p class="text-2xs text-danger" role="alert" data-testid="thread-blocked-error">{wtError}</p>
    {/if}

    <div class="flex flex-wrap items-center gap-2">
      {#if allowable.length > 0}
        <button
          type="button"
          class="btn btn-sm btn-primary"
          disabled={busyId !== null || selected.length === 0}
          data-testid="thread-blocked-allow-retry"
          onclick={() => void allowAndRetry(wt)}
        >
          {busyId === wt.id
            ? i18n.t("installHosts.threadBlocked.retrying")
            : i18n.t("installHosts.threadBlocked.allowAndRetry")}
        </button>
      {/if}
      <button
        type="button"
        class="btn btn-sm"
        disabled={busyId === wt.id}
        data-testid="thread-blocked-not-now"
        onclick={() => dismiss(wt)}
      >
        {i18n.t("installHosts.threadBlocked.notNow")}
      </button>
    </div>
  </div>
{/each}
