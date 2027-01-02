<!--
  Settings → Automation → Sites and secrets: approved package install sites (TAM-174).
  Lists built-in read-only/official package registries and lets the person add or remove custom
  sites (such as a company private registry), scoped either to one project or the whole computer.
  Only the person changes them; tammad refuses agents, the CLI, and paired phones.
-->
<script lang="ts">
  import { untrack } from "svelte";
  import { i18n } from "../../i18n/i18n.svelte";
  import {
    formatInstallHost,
    parseInstallHosts,
    type InstallHostScope,
    type InstallHostsState,
  } from "../../settings/install-hosts";
  import { daemon } from "../../stores/daemon.svelte";
  import { plainText } from "../../text-entry";

  const projects = $derived(daemon.state.projects.filter((p) => !p.scratch));
  let projectId = $state<string>(untrack(() => daemon.state.activeProjectId ?? ""));
  let data = $state<InstallHostsState>({ defaultScope: "project", defaults: [], hosts: [] });
  let scope = $state<InstallHostScope>("project");
  let scopeInitialized = $state(false);
  let newHost = $state("");
  let busy = $state(false);
  let error = $state<string | null>(null);

  async function load(pid: string): Promise<void> {
    error = null;
    try {
      const next = parseInstallHosts(
        await daemon.call({
          op: "governance_install_hosts_list",
          ...(pid ? { project_id: pid } : {}),
        }),
      );
      data = next;
      if (!scopeInitialized) {
        scope = pid ? next.defaultScope : "computer";
        scopeInitialized = true;
      }
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    }
  }

  $effect(() => {
    if (!projectId && projects.length > 0) projectId = projects[0]!.id;
  });
  $effect(() => {
    const pid = projectId;
    untrack(() => void load(pid));
  });

  async function add(): Promise<void> {
    const host = newHost.trim();
    if (!host) return;
    const effectiveScope: InstallHostScope = scope === "project" && !projectId ? "computer" : scope;
    busy = true;
    error = null;
    try {
      await daemon.call({
        op: "governance_install_hosts_add",
        host,
        scope: effectiveScope,
        ...(effectiveScope === "project" && projectId ? { project_id: projectId } : {}),
      });
      newHost = "";
      await load(projectId);
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      busy = false;
    }
  }

  async function remove(entryId: string): Promise<void> {
    busy = true;
    error = null;
    try {
      await daemon.call({ op: "governance_install_hosts_remove", entry_id: entryId });
      await load(projectId);
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      busy = false;
    }
  }
</script>

<section class="card p-4" aria-labelledby="install-hosts-heading" data-testid="settings-install-hosts">
  <h3 id="install-hosts-heading" class="mb-1 text-[13px] font-medium">{i18n.t("installHosts.title")}</h3>
  <p class="mb-2 text-xs leading-relaxed text-muted">{i18n.t("installHosts.intro")}</p>
  <p class="mb-3 rounded bg-surface-2 px-3 py-2 text-2xs leading-relaxed text-muted" data-testid="install-hosts-warning">
    {i18n.t("installHosts.dataWarning")}
  </p>

  {#if data.hosts.length === 0}
    <p class="text-xs text-muted">{i18n.t("installHosts.noCustom")}</p>
  {:else}
    <ul class="divide-y divide-line">
      {#each data.hosts as h (h.entryId)}
        <li class="flex items-center justify-between gap-3 py-2" data-testid="install-hosts-row">
          <div class="min-w-0 flex-1">
            <span class="block truncate font-mono text-xs" dir="ltr">{formatInstallHost(h.host, h.port)}</span>
            <span class="text-2xs text-faint">
              {i18n.t(h.scope === "computer" ? "installHosts.scope.computer" : "installHosts.scope.project")}
            </span>
          </div>
          <button
            type="button"
            class="btn btn-sm"
            disabled={busy}
            aria-label={i18n.t("installHosts.removeFor", { host: formatInstallHost(h.host, h.port) })}
            data-testid="install-hosts-remove"
            onclick={() => void remove(h.entryId)}
          >
            {i18n.t("installHosts.remove")}
          </button>
        </li>
      {/each}
    </ul>
  {/if}

  <form
    class="mt-3 flex flex-wrap items-center gap-2"
    onsubmit={(e) => {
      e.preventDefault();
      void add();
    }}
  >
    <input
      {...plainText}
      class="field min-w-[12rem] flex-1 text-xs"
      dir="ltr"
      maxlength="260"
      placeholder={i18n.t("installHosts.addPlaceholder")}
      aria-label={i18n.t("installHosts.addLabel")}
      bind:value={newHost}
      disabled={busy}
      data-testid="install-hosts-new"
    />
    <select
      class="field text-xs"
      aria-label={i18n.t("installHosts.scope.label")}
      bind:value={scope}
      disabled={busy}
      data-testid="install-hosts-scope"
    >
      {#if projects.length > 0}
        <option value="project">{i18n.t("installHosts.scope.project")}</option>
      {/if}
      <option value="computer">{i18n.t("installHosts.scope.computer")}</option>
    </select>
    <button
      type="submit"
      class="btn btn-sm"
      disabled={!newHost.trim() || busy}
      data-testid="install-hosts-add"
    >
      {i18n.t("installHosts.add")}
    </button>
  </form>

  {#if data.defaults.length > 0}
    <details class="mt-3 text-xs text-muted">
      <summary class="cursor-pointer select-none text-2xs font-medium text-fg">
        {i18n.t("installHosts.defaultsSummary", { count: data.defaults.length })}
      </summary>
      <ul class="mt-1.5 flex flex-wrap gap-1.5" dir="ltr">
        {#each data.defaults as host (host)}
          <li class="rounded bg-surface-2 px-2 py-0.5 font-mono text-2xs">{host}</li>
        {/each}
      </ul>
    </details>
  {/if}

  {#if error}<p class="mt-2 text-xs text-danger" role="alert">{error}</p>{/if}
</section>
