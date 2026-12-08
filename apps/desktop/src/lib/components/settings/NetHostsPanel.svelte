<!--
  Settings → Automation → Sites and secrets (H6): per project, the sites approved to receive
  secrets and the sites that asked who is calling (warn and block lists). Only the person
  changes them; tammad refuses agents and the CLI.
-->
<script lang="ts">
  import { plainText } from "../../text-entry";
  import { untrack } from "svelte";
  import { i18n } from "../../i18n/i18n.svelte";
  import type { MessageKey } from "../../i18n/catalog.en";
  import { daemon } from "../../stores/daemon.svelte";
  import { hostLabel, parseNetHosts, type CallerReason, type NetHosts } from "../../settings/net-hosts";

  const projects = $derived(daemon.state.projects.filter((p) => !p.scratch));
  let projectId = $state<string>(untrack(() => daemon.state.activeProjectId ?? ""));
  let hosts = $state<NetHosts>({ approved: [], listed: [] });
  const approvedSecrets = $derived(hosts.approved.filter((host) => host.kind === "secret"));
  let loading = $state(false);
  let busy = $state(false);
  let error = $state<string | null>(null);
  let newHost = $state("");

  const REASON_KEY: Record<CallerReason, MessageKey> = {
    set_cookie: "netHosts.reason.set_cookie",
    redirect: "netHosts.reason.redirect",
    auth_challenge: "netHosts.reason.auth_challenge",
    flagged_send: "netHosts.reason.flagged_send",
  };

  async function load(id: string): Promise<void> {
    if (!id) return;
    loading = true;
    error = null;
    try {
      const next = parseNetHosts(await daemon.call({ op: "governance_hosts_list", project_id: id }));
      if (id === projectId) hosts = next;
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    if (!projectId && projects.length > 0) projectId = projects[0]!.id;
  });
  $effect(() => {
    const id = projectId;
    untrack(() => void load(id));
  });

  async function act(op: Parameters<typeof daemon.call>[0]): Promise<void> {
    busy = true;
    error = null;
    try {
      await daemon.call(op);
      await load(projectId);
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      busy = false;
    }
  }

  async function add(): Promise<void> {
    const host = newHost.trim().toLowerCase();
    if (!host) return;
    await act({ op: "governance_hosts_grant", project_id: projectId, kind: "secret", host });
    if (!error) newHost = "";
  }
</script>

<div class="mx-auto flex max-w-[44rem] flex-col gap-3 px-6 pb-6" data-testid="settings-net-hosts">
  <p class="rounded-card bg-surface-2 px-4 py-3 text-xs leading-relaxed text-muted">{i18n.t("netHosts.intro")}</p>

  {#if projects.length === 0}
    <p class="px-1 text-xs text-muted">{i18n.t("netHosts.noProject")}</p>
  {:else}
    <label class="flex items-center gap-2 px-1 text-xs">
      {i18n.t("netHosts.project")}
      <select class="field max-w-[16rem] text-xs" bind:value={projectId} data-testid="net-hosts-project">
        {#each projects as p (p.id)}
          <option value={p.id}>{p.name}</option>
        {/each}
      </select>
    </label>

    {#if loading && approvedSecrets.length === 0 && hosts.listed.length === 0}
      <p class="px-1 text-xs text-muted" role="status">{i18n.t("netHosts.loading")}</p>
    {/if}

    <section class="card p-4" aria-label={i18n.t("netHosts.approved")} data-testid="net-hosts-approved">
      <h3 class="mb-1 text-[13px] font-medium">{i18n.t("netHosts.approved")}</h3>
      {#if approvedSecrets.length === 0}
        <p class="text-xs text-muted">{i18n.t("netHosts.noApproved")}</p>
      {/if}
      <ul class="divide-y divide-line">
        {#each approvedSecrets as h (h.entryId)}
          <li class="flex items-center justify-between gap-3 py-2" data-testid="net-hosts-approved-row">
            <span class="min-w-0 flex-1 truncate font-mono text-xs" dir="ltr">{hostLabel(h)}</span>
            <button type="button" class="btn btn-sm" disabled={busy} aria-label={i18n.t("netHosts.revokeFor", { host: hostLabel(h) })} data-testid="net-hosts-revoke" onclick={() => void act({ op: "governance_hosts_revoke", project_id: projectId, entry_id: h.entryId })}>
              {i18n.t("netHosts.revoke")}
            </button>
          </li>
        {/each}
      </ul>
      <form class="mt-2 flex gap-2" onsubmit={(e) => { e.preventDefault(); void add(); }}>
        <input {...plainText} class="field flex-1 text-xs" dir="ltr" maxlength="253" placeholder={i18n.t("netHosts.addPlaceholder")} aria-label={i18n.t("netHosts.addLabel")} bind:value={newHost} data-testid="net-hosts-new" />
        <button type="submit" class="btn btn-sm" disabled={!newHost.trim() || busy} data-testid="net-hosts-add">{i18n.t("netHosts.add")}</button>
      </form>
    </section>

    <section class="card p-4" aria-label={i18n.t("netHosts.listed")} data-testid="net-hosts-listed">
      <h3 class="mb-1 text-[13px] font-medium">{i18n.t("netHosts.listed")}</h3>
      {#if hosts.listed.length === 0}
        <p class="text-xs text-muted">{i18n.t("netHosts.noListed")}</p>
      {/if}
      <ul class="divide-y divide-line">
        {#each hosts.listed as h (h.entryId)}
          <li class="flex flex-wrap items-center justify-between gap-x-3 gap-y-1 py-2" data-testid="net-hosts-listed-row">
            <div class="min-w-0 flex-1 basis-48">
              <p class="truncate font-mono text-xs" dir="ltr">{h.host}</p>
              <p class="text-2xs text-faint">{i18n.t(REASON_KEY[h.reason])} · {i18n.t("netHosts.asks", { count: h.asks })}</p>
            </div>
            <span class="text-2xs {h.list === 'block' ? 'text-danger' : 'text-warn'}" data-testid="net-hosts-list">{i18n.t(h.list === "block" ? "netHosts.list.block" : "netHosts.list.warn")}</span>
            <button type="button" class="btn btn-sm" disabled={busy} aria-label={i18n.t("netHosts.clearFor", { host: h.host })} data-testid="net-hosts-clear" onclick={() => void act({ op: "governance_hosts_clear", project_id: projectId, entry_id: h.entryId })}>
              {i18n.t("netHosts.clear")}
            </button>
          </li>
        {/each}
      </ul>
    </section>
  {/if}
  {#if error}<p class="px-1 text-xs text-danger" role="alert">{error}</p>{/if}
</div>
