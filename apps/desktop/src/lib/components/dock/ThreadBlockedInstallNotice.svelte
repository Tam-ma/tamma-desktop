<!--
  Standalone thread notice when a managed worktree's sandboxed dependency install failed because
  Tamma's per-install proxy blocked one or more sites (TAM-174). Reads hostnames strictly from
  local `worktree.list` (never events), persists across restarts via `registry.json`, updates on
  new blocked sites, and clears once an install succeeds.
-->
<script lang="ts">
  import { untrack } from "svelte";
  import { i18n, type MessageKey } from "../../i18n/i18n.svelte";
  import { normalizeWorktrees, type WorktreeView } from "../../inspect/pr";
  import type { BlockedInstallHostEntry, BlockedInstallReason } from "../../ipc/types";
  import { formatInstallHost } from "../../settings/install-hosts";
  import { daemon } from "../../stores/daemon.svelte";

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
  let dismissedKeys = $state<Record<string, boolean>>({});
  let busyId = $state<string | null>(null);
  let error = $state<string | null>(null);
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

  async function refresh(): Promise<void> {
    if (daemon.connection.phase !== "connected") return;
    const seq = ++loadSeq;
    try {
      const raw = await daemon.request("daemon_call", { op: { op: "worktree_list" } });
      if (seq !== loadSeq) return;
      allWorktrees = normalizeWorktrees(raw);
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
      return !dismissedKeys[dismissKey(wt)];
    }),
  );

  async function allowAndRetry(wt: WorktreeView): Promise<void> {
    if (busyId || !wt.deps) return;
    const allowable = wt.deps.blockedHosts.filter((h) => h.canAllow);
    if (allowable.length === 0) return;
    busyId = wt.id;
    error = null;
    const effectiveProjectId = wt.projectId ?? projectId;
    try {
      for (const entry of allowable) {
        await daemon.call({
          op: "governance_install_hosts_add",
          host: entry.host,
          port: entry.port,
          ...(effectiveProjectId ? { project_id: effectiveProjectId } : { scope: "computer" }),
        });
      }
      await daemon.call({ op: "worktree_deps_retry", worktree_id: wt.id });
      await refresh();
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      busyId = null;
    }
  }

  function dismiss(wt: WorktreeView): void {
    dismissedKeys = { ...dismissedKeys, [dismissKey(wt)]: true };
  }
</script>

{#each visibleWorktrees as wt (wt.id)}
  {@const deps = wt.deps!}
  {@const allowable = deps.blockedHosts.filter((h) => h.canAllow)}
  {@const hasUnallowable = deps.blockedHosts.some((h) => !h.canAllow)}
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
        <li class="rounded bg-surface-2 px-2.5 py-1.5" data-testid="thread-blocked-host-row">
          <div class="flex flex-wrap items-center gap-1.5">
            <code class="font-mono text-xs text-fg" dir="ltr">{formatInstallHost(entry.host, entry.port)}</code>
            {#if entry.requester}
              <span class="rounded bg-surface px-1.5 py-0.5 font-mono text-2xs text-muted" dir="ltr">
                {i18n.t("installHosts.blocked.requestedBy", { requester: entry.requester })}
              </span>
            {/if}
          </div>
          <p class="mt-0.5 text-2xs text-muted">{i18n.t(BLOCKED_HOST_REASON_KEY[entry.reason])}</p>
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

    {#if error}
      <p class="text-2xs text-danger" role="alert" data-testid="thread-blocked-error">{error}</p>
    {/if}

    <div class="flex flex-wrap items-center gap-2">
      {#if allowable.length > 0}
        <button
          type="button"
          class="btn btn-sm btn-primary"
          disabled={busyId !== null}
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
