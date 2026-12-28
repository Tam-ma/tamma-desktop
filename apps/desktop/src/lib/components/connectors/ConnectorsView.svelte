<!--
  Connectors & Sync (D8-6): multi-account connector health (GitHub, GitLab,
  Gitea, Linear, Jira, GitHub Projects v2), the visual branch-stack viewer
  with resumable stack merges, and the proposal-safe document publishing
  flow (typed Work Document → destination → redacted preview → explicit
  confirmation → receipt). Every read and write is one typed `daemon_call`
  op pinned host-side to a single tammad method; governed writes surface the
  daemon's own `GOVERNANCE.CONFIRMATION_REQUIRED` instead of bypassing it.
-->
<script lang="ts">
  import { plainText } from "../../text-entry";
  import { announcer } from "../../a11y/announcer.svelte";
  import {
    catalogIdForAccount,
    CONNECTOR_CATALOG,
    containsSecrets,
    destinationCapability,
    flowReduce,
    healthOf,
    INITIAL_FLOW,
    normalizeAccounts,
    normalizeDocuments,
    normalizeMerge,
    normalizeStacks,
    normalizeStatus,
    PUBLISH_DESTINATIONS,
    receiptFromLawh,
    receiptFromLinear,
    renderPreview,
    repoSlugFromRemoteUrl,
    sanitizeConnectorError,
    stackResumable,
    type AccountStatus,
    type BranchStack,
    type ConnectorAccount,
    type ConnectorCatalogId,
    type FlowAction,
    type PublishDestination,
    type SyncHealth,
    type WorkDocument,
  } from "../../connectors/model";
  import { i18n } from "../../i18n/i18n.svelte";
  import { arr, obj, s, type DaemonOp } from "../../ipc/daemon-ops";
  import { daemon } from "../../stores/daemon.svelte";
  import { NO_KEY_STORE_NOTE } from "../../secrets/secrets";
  import { ui } from "../../stores/ui.svelte";
  import { typeName } from "../../lineage/model";
  import { missingToolFromError, type SystemToolId } from "../../tools/install-links";
  import Icon, { type IconName } from "../primitives/Icon.svelte";
  import ToolInstallHelp from "../tools/ToolInstallHelp.svelte";
  import ConnectorConnectDialog from "./ConnectorConnectDialog.svelte";
  import JuiceConnectorCard from "./JuiceConnectorCard.svelte";

  type Tab = "accounts" | "stacks" | "publish";
  let tab = $state<Tab>("accounts");

  const call = (op: DaemonOp) => daemon.request("daemon_call", { op });
  const message = (e: unknown) => sanitizeConnectorError(e);

  // -- accounts -------------------------------------------------------------------
  let accounts = $state<ConnectorAccount[] | null>(null);
  let accountsError = $state<string | null>(null);
  /** Accounts show a few at a time so the page fits one window (visual system §5.5). */
  const ACCOUNTS_PER_PAGE = 4;
  let accountPage = $state(0);
  const accountPages = $derived(Math.max(1, Math.ceil((accounts?.length ?? 0) / ACCOUNTS_PER_PAGE)));
  const accountPageIndex = $derived(Math.min(accountPage, accountPages - 1));
  const shownAccounts = $derived((accounts ?? []).slice(accountPageIndex * ACCOUNTS_PER_PAGE, (accountPageIndex + 1) * ACCOUNTS_PER_PAGE));
  let statuses = $state<Record<string, AccountStatus>>({});
  let probing = $state<string | null>(null);
  let syncing = $state<string | null>(null);
  let removingSync = $state<string | null>(null);
  let initialResources = $state<Record<string, string>>({});
  let connectModal = $state<{ catalogId: ConnectorCatalogId; reconnectAccount: ConnectorAccount | null } | null>(null);
  let confirmDisconnect = $state<string | null>(null);
  let disconnecting = $state<string | null>(null);
  let disconnectErrors = $state<Record<string, string>>({});

  // -- per-project confirmed repositories -----------------------------------------
  type ConfirmedProjectRepo = { projectId: string; host: string; repo: string };
  let confirmedRepos = $state<Record<string, ConfirmedProjectRepo>>({});
  let localOnlyProjects = $state<Record<string, boolean>>({});
  let detectedProjectRepos = $state<Record<string, { host: string; repo: string }>>({});
  let editingProjectRepo = $state<string | null>(null);
  let projectRepoDrafts = $state<Record<string, string>>({});
  let savingProjectRepo = $state<string | null>(null);

  const hasForgeAccount = $derived(
    (accounts ?? []).some((a) => a.kind === "github" || a.kind === "gitlab" || a.kind === "gitea"),
  );
  const projectList = $derived(daemon.state.projects.filter((p) => !p.scratch));

  function parseHostAndSlug(remoteUrl: string): { host: string; repo: string } | null {
    const slug = repoSlugFromRemoteUrl(remoteUrl);
    if (!slug) return null;
    const trimmed = remoteUrl.trim();
    const scp = /^[^@\s/]+@([^:\s/]+):/.exec(trimmed);
    if (scp) return { host: scp[1]!.toLowerCase(), repo: slug };
    try {
      return { host: new URL(trimmed).hostname.toLowerCase(), repo: slug };
    } catch {
      return { host: "github.com", repo: slug };
    }
  }

  async function loadProjectRepos(): Promise<void> {
    if (projectList.length === 0) return;
    try {
      const raw = obj(await call({ op: "connector_project_repo_list" }));
      const next: Record<string, ConfirmedProjectRepo> = {};
      for (const item of arr(raw["repos"])) {
        const r = obj(item);
        const pid = s(r["project_id"]);
        const repo = s(r["repo"]);
        if (pid && repo) {
          next[pid] = { projectId: pid, host: s(r["host"], "github.com"), repo };
        }
      }
      confirmedRepos = next;
    } catch {
      // Best-effort when running against mocks or older daemons.
    }
    try {
      const raw = obj(await call({ op: "connector_project_local_only_list" }));
      const nextLocal: Record<string, boolean> = {};
      for (const pid of arr(raw["projects"])) {
        const id = s(pid);
        if (id) nextLocal[id] = true;
      }
      localOnlyProjects = nextLocal;
    } catch {
      // Best-effort.
    }
    const detected: Record<string, { host: string; repo: string }> = {};
    for (const proj of projectList) {
      try {
        const raw = obj(await call({ op: "project_repos_list", project_id: proj.id }));
        for (const entry of arr(raw["repos"])) {
          const r = obj(entry);
          if (s(r["state"], "active") === "excluded") continue;
          const parsed = parseHostAndSlug(s(r["remote_url"]));
          if (parsed) {
            detected[proj.id] = parsed;
            break;
          }
        }
      } catch {
        // Best-effort.
      }
    }
    detectedProjectRepos = detected;
  }

  async function confirmProjectRepo(projectId: string, projectName: string, host: string, repo: string): Promise<void> {
    const trimmed = repo.trim().replace(/^repo:/i, "");
    if (!trimmed) return;
    savingProjectRepo = projectId;
    try {
      await call({ op: "connector_project_repo_confirm", project_id: projectId, host: host || "github.com", repo: trimmed });
      confirmedRepos = { ...confirmedRepos, [projectId]: { projectId, host: host || "github.com", repo: trimmed } };
      editingProjectRepo = null;
      ui.notice = { level: "info", message: i18n.t("connectors.projectRepo.saved", { repo: trimmed, project: projectName }) };
    } catch (e) {
      ui.notice = { level: "error", message: message(e) };
    } finally {
      savingProjectRepo = null;
    }
  }

  async function removeProjectRepo(projectId: string, projectName: string): Promise<void> {
    savingProjectRepo = projectId;
    try {
      await call({ op: "connector_project_repo_remove", project_id: projectId });
      const next = { ...confirmedRepos };
      delete next[projectId];
      confirmedRepos = next;
      editingProjectRepo = null;
      ui.notice = { level: "info", message: i18n.t("connectors.projectRepo.removed", { project: projectName }) };
    } catch (e) {
      ui.notice = { level: "error", message: message(e) };
    } finally {
      savingProjectRepo = null;
    }
  }

  async function undoLocalOnly(projectId: string, projectName: string): Promise<void> {
    savingProjectRepo = projectId;
    try {
      await call({ op: "connector_project_local_only_set", project_id: projectId, local_only: false });
      const next = { ...localOnlyProjects };
      delete next[projectId];
      localOnlyProjects = next;
      ui.notice = { level: "info", message: i18n.t("connectors.projectRepo.localOnlyUndone", { project: projectName }) };
    } catch (e) {
      ui.notice = { level: "error", message: message(e) };
    } finally {
      savingProjectRepo = null;
    }
  }

  const CATALOG_ICON: Record<ConnectorCatalogId, IconName> = {
    github: "branch",
    "github-enterprise": "server",
    gitlab: "branch",
    gitea: "code",
    linear: "ticket",
    jira: "kanban",
  };

  function connectedCount(catalogId: ConnectorCatalogId): number {
    return (accounts ?? []).filter((a) => catalogIdForAccount(a) === catalogId).length;
  }

  function openConnect(catalogId: ConnectorCatalogId, reconnectAccount: ConnectorAccount | null = null): void {
    connectModal = { catalogId, reconnectAccount };
  }

  async function disconnectAccount(account: ConnectorAccount): Promise<void> {
    disconnecting = account.id;
    delete disconnectErrors[account.id];
    try {
      await call({ op: "connector_account_remove", account_id: account.id });
      confirmDisconnect = null;
      await loadAccounts();
      ui.notice = { level: "info", message: i18n.t("connectors.disconnected", { account: account.login || account.id }) };
    } catch (e) {
      const msg = message(e);
      disconnectErrors[account.id] = msg;
      ui.notice = { level: "error", message: msg };
    } finally {
      disconnecting = null;
    }
  }

  function resourceHint(account: ConnectorAccount): string {
    if (account.kind === "jira") return "jira_project:KEY";
    if (account.kind === "github_projects") return "github_project:PROJECT_ID";
    return "repo:owner/repository";
  }

  async function loadAccounts(): Promise<void> {
    accountsError = null;
    try {
      accounts = normalizeAccounts(await call({ op: "connector_account_list" }));
      for (const a of accounts) void loadStatus(a.id, false);
      if (accounts.some((a) => a.kind === "github" || a.kind === "gitlab" || a.kind === "gitea")) {
        void loadProjectRepos();
      }
    } catch (e) {
      accounts = [];
      accountsError = message(e);
    }
  }
  async function loadStatus(id: string, probe: boolean): Promise<void> {
    if (probe) probing = id;
    try {
      statuses[id] = normalizeStatus(await call({ op: "connector_account_status", account_id: id, probe }));
    } catch (e) {
      statuses[id] = { probe: { ok: false, reason: message(e) }, sync: [], budget: null, mutations: {} };
    } finally {
      if (probe) probing = null;
    }
  }
  function syncError(code: unknown, provider: string, fallback: string): string {
    if (code === "CONNECTOR.OFFLINE") return i18n.t("connectors.unreachable", { provider });
    if (code === "CONNECTOR.AUTH.EXPIRED") return i18n.t("connectors.reconnect", { provider });
    if (code === "CONNECTOR.THROTTLED") return i18n.t("connectors.throttled", { provider });
    return fallback;
  }
  async function syncNow(resource: string, account: ConnectorAccount): Promise<void> {
    const provider = i18n.t(`connectors.kind.${account.kind}`);
    const activeProjectId = daemon.activeProject?.id ?? null;
    syncing = account.id;
    try {
      const report = obj(
        await call({
          op: "connector_sync_run",
          resource,
          account_id: account.id,
          ...(activeProjectId && resource.startsWith("repo:") ? { project_id: activeProjectId } : {}),
        }),
      );
      await loadStatus(account.id, false);
      if (report["partial"] === true) {
        const first = obj(arr(report["errors"])[0]);
        ui.notice = { level: "error", message: syncError(first["code"], provider, i18n.t("connectors.partial", { resource })) };
        return;
      }
      const count = report["changed"];
      const result = typeof count === "number" ? i18n.t("connectors.changed", { resource, count }) : i18n.t("connectors.synced", { resource });
      ui.notice = { level: "info", message: result };
      announcer.announce("transport", { state: result });
    } catch (e) {
      ui.notice = { level: "error", message: syncError(obj(e)["code"], provider, message(e)) };
    } finally {
      syncing = null;
    }
  }

  async function removeSyncedResource(resource: string, account: ConnectorAccount): Promise<void> {
    const provider = i18n.t(`connectors.kind.${account.kind}`);
    const key = `${account.id}|${resource}`;
    removingSync = key;
    try {
      await call({ op: "connector_sync_remove", account_id: account.id, resource });
      await loadStatus(account.id, false);
      ui.notice = { level: "info", message: i18n.t("connectors.syncRemoved", { resource, provider }) };
    } catch (e) {
      ui.notice = { level: "error", message: message(e) };
    } finally {
      removingSync = null;
    }
  }

  const HEALTH: Record<SyncHealth, { icon: IconName; cls: string }> = {
    healthy: { icon: "checkCircle", cls: "text-ok" },
    stale: { icon: "clock", cls: "text-warn" },
    expired: { icon: "key", cls: "text-danger" },
    degraded: { icon: "alert", cls: "text-warn" },
    unknown: { icon: "circleDashed", cls: "text-muted" },
  };

  // -- stacks -----------------------------------------------------------------------
  let stacks = $state<BranchStack[] | null>(null);
  let stacksError = $state<string | null>(null);
  let stacksMissingTool = $state<SystemToolId | null>(null);
  let merging = $state<string | null>(null);
  let confirmMerge = $state<string | null>(null);
  let mergeNote = $state<string | null>(null);

  async function loadStacks(): Promise<void> {
    stacksError = null;
    stacksMissingTool = null;
    try {
      stacks = normalizeStacks(await call({ op: "stack_list" }));
    } catch (e) {
      stacks = [];
      stacksError = message(e);
      stacksMissingTool = missingToolFromError(e);
    }
  }
  async function merge(st: BranchStack): Promise<void> {
    merging = st.id;
    mergeNote = null;
    try {
      const out = normalizeMerge(await call({ op: "stack_merge", stack_id: st.id, confirmed: true }));
      mergeNote = out.status === "merged" ? i18n.t("connectors.stack.merged", { count: out.reconciled.length }) : i18n.t("connectors.stack.paused", { reason: out.reason ?? "—" });
      if (out.stack && stacks) stacks = stacks.map((x) => (x.id === out.stack?.id ? out.stack : x));
      announcer.announce("workflow", { name: st.name, status: out.status });
    } catch (e) {
      mergeNote = message(e);
    } finally {
      merging = null;
      confirmMerge = null;
    }
  }

  // -- publishing -----------------------------------------------------------------
  let documents = $state<WorkDocument[] | null>(null);
  let docsError = $state<string | null>(null);
  let flow = $state(INITIAL_FLOW);
  let linearProject = $state("tamma-desktop");
  const dispatch = (a: FlowAction) => (flow = flowReduce(flow, a));
  const selectedDoc = $derived(documents?.find((d) => d.id === flow.documentId) ?? null);
  const preview = $derived(selectedDoc && flow.destination ? renderPreview(selectedDoc, flow.destination) : []);

  async function loadDocuments(): Promise<void> {
    docsError = null;
    try {
      documents = normalizeDocuments(await call({ op: "document_list", limit: 100 }));
    } catch (e) {
      documents = [];
      docsError = message(e);
    }
  }
  async function publish(): Promise<void> {
    const doc = selectedDoc;
    const dest = flow.destination;
    // Fail closed: never send a document whose preview had to be redacted.
    if (doc && containsSecrets(doc)) return;
    dispatch({ type: "publish" });
    if (flow.step !== "publishing" || !doc || !dest) return;
    try {
      if (dest === "linear") {
        const raw = await call({ op: "linear_doc_publish", linear_project_id: linearProject.trim(), document_id: doc.id, title: doc.title, confirmed: true });
        dispatch({ type: "receipt", receipt: receiptFromLinear(raw, Date.now()) });
      } else if (dest === "reading_room") {
        const raw = await call({ op: "lawh_publish_document", document: { document_id: doc.id, document_type: doc.type, schema_version: doc.schemaVersion, revision: doc.revision, digest: doc.digest, title: doc.title, body: doc.body } });
        dispatch({ type: "receipt", receipt: receiptFromLawh(raw, Date.now()) });
      }
      announcer.announce("workflow", { name: doc.title, status: i18n.t("connectors.publish.published") });
    } catch (e) {
      dispatch({ type: "fail", error: message(e) });
      announcer.announce("error", { message: message(e) });
    }
  }

  $effect(() => {
    if (daemon.connection.phase !== "connected") return;
    if (tab === "accounts" && accounts === null) void loadAccounts();
    if (tab === "stacks" && stacks === null) void loadStacks();
    if (tab === "publish") {
      if (documents === null) void loadDocuments();
      if (accounts === null) void loadAccounts();
    }
  });

  const TABS: { id: Tab; icon: IconName }[] = [
    { id: "accounts", icon: "key" },
    { id: "stacks", icon: "layers" },
    { id: "publish", icon: "upload" },
  ];
  const DEST_ICON: Record<PublishDestination, IconName> = { linear: "ticket", reading_room: "book", forge: "branch" };

  /** Whether keys go to this computer's secure key store; false means the private-file fallback. */
  let keyStore = $state<boolean | null>(null);
  $effect(() => {
    if (!daemon.isLive) return;
    void daemon.keyStoreReady().then((v) => (keyStore = v)).catch(() => {});
  });
</script>

<div class="mx-auto flex max-w-5xl flex-col gap-3 px-6 pb-6" data-testid="connectors-view">
  <div class="seg self-start" role="tablist" aria-label={i18n.t("connectors.tabs")}>
    {#each TABS as t (t.id)}
      <button type="button" role="tab" aria-selected={tab === t.id} onclick={() => (tab = t.id)} data-testid="connectors-tab-{t.id}"><Icon name={t.icon} size={13} />{i18n.t(`connectors.tab.${t.id}`)}</button>
    {/each}
  </div>

  {#if tab === "accounts"}
    <section aria-labelledby="conn-accounts-title" class="flex flex-col gap-3">
      <div class="flex flex-col gap-2">
        <h2 id="conn-accounts-title" class="text-sm font-semibold">{i18n.t("connectors.accounts.title")}</h2>
        {#if keyStore === false}<p class="text-xs text-warn" role="note" data-testid="no-key-store">{NO_KEY_STORE_NOTE}</p>{/if}
        {#if accountsError}<p class="text-xs text-warn" role="alert">{i18n.t("connectors.loadError", { reason: accountsError })}</p>{/if}
        {#if accounts === null}
          <p class="text-xs text-muted" role="status">{i18n.t("connectors.loading")}</p>
        {:else}
          <ul class="flex flex-col gap-2">
            {#each shownAccounts as a (a.id)}
              {@const st = statuses[a.id] ?? null}
              {@const h = healthOf(a, st)}
              <li class="card flex flex-col gap-2 p-3 text-xs" data-testid="connector-{a.id}" data-health={h}>
                <div class="flex flex-wrap items-center gap-2">
                  <span class="chip !h-5 font-mono text-2xs">{i18n.t(`connectors.kind.${a.kind}`)}</span>
                  <span class="font-medium">{a.id}</span>
                  <span class="text-muted">{a.login}@{a.host}</span>
                  <span class="ms-auto flex items-center gap-1 {HEALTH[h].cls}"><Icon name={HEALTH[h].icon} size={13} />{i18n.t(`connectors.health.${h}`)}</span>
                </div>
                {#if !a.writable}<p class="text-2xs text-muted">{i18n.t("connectors.readOnly", { reason: a.writeReason ?? "—" })}</p>{/if}
                {#if st?.probe && !st.probe.ok}<p class="text-2xs text-danger">{syncError(st.probe.code, i18n.t(`connectors.kind.${a.kind}`), st.probe.reason ?? "")}</p>{/if}
                {#if st}
                  <div class="flex flex-wrap items-center gap-2 text-2xs text-muted">
                    {#if st.sync.length === 0}
                      <span>{i18n.t("connectors.neverSynced")}</span>
                      {#if a.kind !== "linear"}
                        <input {...plainText} class="field !h-7 !w-56" aria-label={i18n.t("connectors.resource")} data-testid="connector-resource-{a.id}" placeholder={resourceHint(a)} bind:value={initialResources[a.id]} />
                      {/if}
                      <button type="button" class="btn btn-sm btn-ghost" data-testid="connector-sync-first-{a.id}" disabled={syncing !== null || (a.kind !== "linear" && !initialResources[a.id]?.trim())} onclick={() => void syncNow(a.kind === "linear" ? "linear" : (initialResources[a.id] ?? "").trim(), a)}>{syncing === a.id ? i18n.t("connectors.syncing") : i18n.t("connectors.syncNow")}</button>
                    {/if}
                    {#each st.sync as c (c.resource)}
                      {@const removeKey = `${a.id}|${c.resource}`}
                      <span class="flex items-center gap-1 rounded-md bg-surface-2 px-2 py-0.5 {c.stale ? 'text-warn' : ''}">
                        <span class="font-mono">{c.resource}</span>· {c.syncedAt ? i18n.t("connectors.syncedAt", { time: i18n.time(c.syncedAt) }) : i18n.t("connectors.neverSynced")}
                        <button type="button" class="btn btn-sm btn-ghost !h-5" disabled={syncing !== null || removingSync !== null} onclick={() => void syncNow(c.resource, a)} data-testid="connector-sync-{a.id}-{c.resource}">{syncing === a.id ? i18n.t("connectors.syncing") : i18n.t("connectors.syncNow")}</button>
                        <button type="button" class="btn btn-sm btn-ghost !h-5 text-muted hover:text-danger" disabled={syncing !== null || removingSync !== null} onclick={() => void removeSyncedResource(c.resource, a)} data-testid="connector-sync-remove-{a.id}-{c.resource}">{removingSync === removeKey ? i18n.t("connectors.removingSync") : i18n.t("connectors.removeSync")}</button>
                      </span>
                    {/each}
                    {#if st.budget}<span>{i18n.t("connectors.budget", { remaining: st.budget.remaining, limit: st.budget.limit })}</span>{/if}
                    {#if (st.mutations["quarantined"] ?? 0) > 0}<span class="text-warn">{i18n.t("connectors.quarantined", { count: st.mutations["quarantined"] ?? 0 })}</span>{/if}
                  </div>
                {/if}
                {#if disconnectErrors[a.id]}<p class="text-2xs text-danger" role="alert">{disconnectErrors[a.id]}</p>{/if}
                <div class="flex flex-wrap items-center gap-2 pt-0.5">
                  <button type="button" class="btn btn-sm" disabled={probing === a.id} onclick={() => void loadStatus(a.id, true)} data-testid="connector-probe-{a.id}">{probing === a.id ? i18n.t("connectors.probing") : i18n.t("connectors.probe")}</button>
                  <button type="button" class="btn btn-sm btn-ghost" onclick={() => openConnect(catalogIdForAccount(a), a)} data-testid="connector-reconnect-{a.id}">{i18n.t("connectors.reconnectAction")}</button>
                  {#if confirmDisconnect === a.id}
                    <button type="button" class="btn btn-sm border-danger/50 text-danger" disabled={disconnecting === a.id} onclick={() => void disconnectAccount(a)} data-testid="connector-disconnect-confirm-{a.id}">{i18n.t("connectors.confirmDisconnect")}</button>
                    <button type="button" class="btn btn-sm btn-ghost" disabled={disconnecting === a.id} onclick={() => (confirmDisconnect = null)} data-testid="connector-disconnect-cancel-{a.id}">{i18n.t("common.cancel")}</button>
                  {:else}
                    <button type="button" class="btn btn-sm btn-ghost text-muted hover:text-danger" onclick={() => (confirmDisconnect = a.id)} data-testid="connector-disconnect-{a.id}">{i18n.t("connectors.disconnect")}</button>
                  {/if}
                </div>
              </li>
            {:else}
              <li class="card flex items-center gap-3 px-4 py-3 text-xs text-muted" data-testid="connectors-empty">
                <Icon name="key" size={16} class="shrink-0 text-faint" />
                <span>{i18n.t("connectors.emptyBody")}</span>
              </li>
            {/each}
          </ul>
          {#if accountPages > 1}
            <nav class="flex items-center justify-end gap-2 text-xs text-muted" aria-label={i18n.t("connectors.accounts.title")} data-testid="connectors-pager">
              <span class="tabular-nums" aria-live="polite">{accountPageIndex * ACCOUNTS_PER_PAGE + 1}–{Math.min((accountPageIndex + 1) * ACCOUNTS_PER_PAGE, accounts.length)} / {accounts.length}</span>
              <button type="button" class="icon-btn" aria-label={i18n.t("common.previous")} disabled={accountPageIndex === 0} onclick={() => (accountPage = accountPageIndex - 1)} data-testid="connector-accounts-previous"><Icon name="chevronRight" size={14} class="rotate-180 rtl:rotate-0" /></button>
              <button type="button" class="icon-btn" aria-label={i18n.t("common.next")} disabled={accountPageIndex >= accountPages - 1} onclick={() => (accountPage = accountPageIndex + 1)} data-testid="connector-accounts-next"><Icon name="chevronRight" size={14} class="rtl:rotate-0" /></button>
            </nav>
          {/if}
        {/if}
      </div>

      {#if hasForgeAccount && projectList.length > 0}
        <div class="flex flex-col gap-2" data-testid="connector-project-repos">
          <h3 class="text-sm font-semibold">{i18n.t("connectors.projectRepo.title")}</h3>
          <div role="list" class="flex flex-col gap-2">
            {#each projectList as proj (proj.id)}
              {@const confirmed = confirmedRepos[proj.id] ?? null}
              {@const isLocalOnly = localOnlyProjects[proj.id] === true}
              {@const detected = detectedProjectRepos[proj.id] ?? null}
              {@const editing = editingProjectRepo === proj.id}
              <div role="listitem" class="card flex flex-col gap-2 p-3 text-xs" data-testid="connector-project-repo-{proj.id}">
                <div class="flex flex-wrap items-center gap-2">
                  <span class="font-medium text-fg">{proj.name}</span>
                  {#if isLocalOnly && !editing}
                    <span class="chip !h-5 text-2xs text-muted" data-testid="connector-project-local-only-{proj.id}">
                      {i18n.t("connectors.projectRepo.localOnlyBadge")}
                    </span>
                    <div class="ms-auto flex items-center gap-1.5">
                      <button
                        type="button"
                        class="btn btn-sm btn-ghost"
                        disabled={savingProjectRepo === proj.id}
                        onclick={() => void undoLocalOnly(proj.id, proj.name)}
                        data-testid="connector-project-local-only-undo-{proj.id}"
                      >
                        {i18n.t("connectors.projectRepo.undoLocalOnly")}
                      </button>
                    </div>
                  {:else if confirmed && !editing}
                    <span class="chip !h-5 font-mono text-2xs text-ok" data-testid="connector-project-repo-confirmed-{proj.id}">
                      {confirmed.host}/{confirmed.repo}
                    </span>
                    <div class="ms-auto flex items-center gap-1.5">
                      <button
                        type="button"
                        class="btn btn-sm btn-ghost"
                        disabled={savingProjectRepo === proj.id}
                        onclick={() => {
                          projectRepoDrafts[proj.id] = confirmed.repo;
                          editingProjectRepo = proj.id;
                        }}
                        data-testid="connector-project-repo-change-{proj.id}"
                      >
                        {i18n.t("connectors.projectRepo.change")}
                      </button>
                      <button
                        type="button"
                        class="btn btn-sm btn-ghost text-muted hover:text-danger"
                        disabled={savingProjectRepo === proj.id}
                        onclick={() => void removeProjectRepo(proj.id, proj.name)}
                        data-testid="connector-project-repo-remove-{proj.id}"
                      >
                        {i18n.t("connectors.projectRepo.remove")}
                      </button>
                    </div>
                  {:else if !editing && detected}
                    <span class="text-muted">
                      {i18n.t("connectors.projectRepo.ask", { repo: detected.repo, project: proj.name })}
                    </span>
                    <div class="ms-auto flex items-center gap-1.5">
                      <button
                        type="button"
                        class="btn btn-sm btn-primary"
                        disabled={savingProjectRepo === proj.id}
                        onclick={() => void confirmProjectRepo(proj.id, proj.name, detected.host, detected.repo)}
                        data-testid="connector-project-repo-confirm-{proj.id}"
                      >
                        {savingProjectRepo === proj.id
                          ? i18n.t("connectors.projectRepo.confirming")
                          : i18n.t("connectors.projectRepo.confirm", { repo: detected.repo })}
                      </button>
                      <button
                        type="button"
                        class="btn btn-sm btn-ghost"
                        disabled={savingProjectRepo === proj.id}
                        onclick={() => {
                          projectRepoDrafts[proj.id] = detected.repo;
                          editingProjectRepo = proj.id;
                        }}
                        data-testid="connector-project-repo-change-{proj.id}"
                      >
                        {i18n.t("connectors.projectRepo.change")}
                      </button>
                    </div>
                  {:else}
                    <span class="text-muted">
                      {i18n.t("connectors.projectRepo.askManual", { project: proj.name })}
                    </span>
                    <div class="ms-auto flex items-center gap-1.5">
                      <input
                        {...plainText}
                        class="field !h-7 !w-52 font-mono text-xs"
                        aria-label={i18n.t("connectors.projectRepo.title")}
                        placeholder="owner/repository"
                        bind:value={projectRepoDrafts[proj.id]}
                        data-testid="connector-project-repo-input-{proj.id}"
                      />
                      <button
                        type="button"
                        class="btn btn-sm btn-primary"
                        disabled={savingProjectRepo === proj.id || !(projectRepoDrafts[proj.id] ?? "").trim()}
                        onclick={() =>
                          void confirmProjectRepo(
                            proj.id,
                            proj.name,
                            confirmed?.host ?? detected?.host ?? "github.com",
                            projectRepoDrafts[proj.id] ?? "",
                          )}
                        data-testid="connector-project-repo-save-{proj.id}"
                      >
                        {savingProjectRepo === proj.id
                          ? i18n.t("connectors.projectRepo.confirming")
                          : i18n.t("connectors.projectRepo.confirmBtn")}
                      </button>
                      {#if editing}
                        <button
                          type="button"
                          class="btn btn-sm btn-ghost"
                          disabled={savingProjectRepo === proj.id}
                          onclick={() => (editingProjectRepo = null)}
                        >
                          {i18n.t("common.cancel")}
                        </button>
                      {/if}
                    </div>
                  {/if}
                </div>
              </div>
            {/each}
          </div>
        </div>
      {/if}

      <div class="flex flex-col gap-2">
        <h3 class="text-sm font-semibold">{i18n.t("connectors.availableTitle")}</h3>
        <div class="grid gap-2 sm:grid-cols-2 lg:grid-cols-3">
          {#each CONNECTOR_CATALOG as item (item.id)}
            {@const count = connectedCount(item.id)}
            <article class="card flex flex-col justify-between gap-2.5 p-3 text-xs" data-testid="connector-catalog-{item.id}">
              <div class="flex flex-col gap-1">
                <div class="flex items-center gap-2">
                  <Icon name={CATALOG_ICON[item.id]} size={14} class="text-muted" />
                  <span class="font-semibold text-fg">{item.name}</span>
                  {#if count > 0}
                    <span class="chip ms-auto !h-5 text-2xs text-ok">{i18n.t("connectors.connectedCount", { count })}</span>
                  {/if}
                </div>
                <p class="leading-relaxed text-muted">{item.description}</p>
              </div>
              <button type="button" class="btn btn-sm self-start" onclick={() => openConnect(item.id)} data-testid="connector-connect-{item.id}">
                {i18n.t("connectors.connect")}
              </button>
            </article>
          {/each}
          <JuiceConnectorCard />
        </div>
      </div>
    </section>
  {:else if tab === "stacks"}
    <section aria-labelledby="conn-stacks-title" class="flex flex-col gap-2">
      <h2 id="conn-stacks-title" class="text-sm font-semibold">{i18n.t("connectors.stacks.title")}</h2>
      {#if stacksError}<p class="text-xs text-warn" role="alert">{i18n.t("connectors.loadError", { reason: stacksError })}</p>{/if}
      {#if stacksMissingTool}<ToolInstallHelp tool={stacksMissingTool} compact />{/if}
      {#if mergeNote}<p class="text-xs text-muted" role="status" data-testid="merge-note">{mergeNote}</p>{/if}
      {#if stacks === null}
        <p class="text-xs text-muted" role="status">{i18n.t("connectors.loading")}</p>
      {:else}
        {#each stacks as st (st.id)}
          <article class="card p-3 text-xs" data-testid="stack-{st.id}" data-status={st.status}>
            <div class="flex flex-wrap items-center gap-2">
              <Icon name="layers" size={14} class="text-faint" />
              <h3 class="font-semibold">{st.name}</h3>
              <span class="font-mono text-muted">{st.repo}</span>
              <span class="chip !h-5 text-2xs">{i18n.t(`connectors.stack.status.${st.status === "merged" || st.status === "interrupted" || st.status === "paused" ? st.status : "open"}`)}</span>
            </div>
            <ol class="mt-3 flex flex-col gap-1" aria-label={i18n.t("connectors.stack.legs")}>
              <li class="flex items-center gap-2 font-mono text-muted"><Icon name="branch" size={12} />{st.trunk}</li>
              {#each st.legs as leg (leg.branch)}
                <li class="flex items-center gap-2" style:padding-inline-start="{(leg.position + 1) * 14}px" data-testid="leg-{leg.branch}" data-merge={leg.mergeState}>
                  <Icon name={leg.mergeState === "merged" ? "merge" : "branch"} size={12} class={leg.mergeState === "merged" ? "text-ok" : "text-muted"} />
                  <span class="font-mono">{leg.branch}</span>
                  {#if leg.pr !== null}<span class="chip !h-5 text-2xs">PR #{leg.pr}</span>{/if}
                  <span class="text-2xs {leg.mergeState === 'merged' ? 'text-ok' : 'text-muted'}">{i18n.t(leg.mergeState === "merged" ? "connectors.leg.merged" : "connectors.leg.pending")}</span>
                  <span class="ms-auto font-mono text-2xs text-faint">{leg.tip}</span>
                </li>
              {/each}
            </ol>
            {#if st.status !== "merged"}
              <div class="mt-3 flex flex-wrap items-center gap-2 border-t border-line pt-2">
                {#if confirmMerge === st.id}
                  <span class="text-warn">{i18n.t("connectors.stack.confirm", { count: st.legs.filter((l) => l.mergeState !== "merged").length })}</span>
                  <button type="button" class="btn btn-sm btn-primary" disabled={merging === st.id} onclick={() => void merge(st)} data-testid="stack-merge-confirm">{i18n.t("connectors.stack.confirmAction")}</button>
                  <button type="button" class="btn btn-sm" onclick={() => (confirmMerge = null)} data-testid="stack-merge-cancel">{i18n.t("common.cancel")}</button>
                {:else}
                  <button type="button" class="btn btn-sm" onclick={() => (confirmMerge = st.id)} data-testid="stack-merge">{stackResumable(st) ? i18n.t("connectors.stack.resume") : i18n.t("connectors.stack.merge")}</button>
                  {#if stackResumable(st)}<span class="text-2xs text-muted">{i18n.t("connectors.stack.resumeNote")}</span>{/if}
                {/if}
              </div>
            {/if}
          </article>
        {:else}
          <div class="card flex flex-col items-center gap-2 p-8 text-center text-xs text-muted" data-testid="stacks-empty">
            <Icon name="layers" size={24} class="text-faint" />
            <h3 class="text-sm font-semibold text-fg">{i18n.t("connectors.stacks.emptyTitle")}</h3>
            {i18n.t("connectors.stacks.emptyBody")}
          </div>
        {/each}
      {/if}
    </section>
  {:else}
    <section aria-labelledby="conn-publish-title" class="flex flex-col gap-3" data-testid="publish-flow" data-step={flow.step}>
      <h2 id="conn-publish-title" class="text-sm font-semibold">{i18n.t("connectors.publish.title")}</h2>
      <ol class="flex flex-wrap gap-1.5 text-2xs" aria-label={i18n.t("connectors.publish.steps")}>
        {#each ["select", "destination", "preview", "receipt"] as const as s (s)}
          <li class="chip {flow.step === s || (s === 'receipt' && flow.step === 'publishing') ? 'border-accent text-accent' : ''}">{i18n.t(`connectors.publish.step.${s}`)}</li>
        {/each}
      </ol>
      {#if docsError}<p class="text-xs text-warn" role="alert">{i18n.t("connectors.loadError", { reason: docsError })}</p>{/if}

      {#if flow.step === "select"}
        {#if documents === null}
          <p class="text-xs text-muted" role="status">{i18n.t("connectors.loading")}</p>
        {:else}
          <ul class="grid gap-1.5 sm:grid-cols-2">
            {#each documents as d (d.id)}
              <li>
                <button type="button" class="card flex w-full items-center gap-2 p-2.5 text-start text-xs hover:border-border" onclick={() => dispatch({ type: "select", documentId: d.id })} data-testid="publish-doc-{d.id}">
                  <span class="chip !h-5 text-2xs">{typeName(d.type)}</span>
                  <span class="min-w-0 flex-1 truncate">{d.title}</span>
                  <span class="text-2xs {d.state === 'accepted' ? 'text-ok' : 'text-muted'}">{d.state} · r{d.revision}</span>
                </button>
              </li>
            {:else}
              <li class="text-xs text-muted">{i18n.t("connectors.publish.noDocs")}</li>
            {/each}
          </ul>
        {/if}
      {:else if flow.step === "destination" && selectedDoc}
        <p class="text-xs">{i18n.t("connectors.publish.chosen", { title: selectedDoc.title, revision: selectedDoc.revision })}</p>
        <div class="grid gap-2 sm:grid-cols-3" role="radiogroup" aria-label={i18n.t("connectors.publish.destination")}>
          {#each PUBLISH_DESTINATIONS as dest (dest)}
            {@const cap = destinationCapability(dest, accounts ?? [])}
            <button type="button" role="radio" aria-checked={false} class="card flex flex-col items-start gap-1 p-3 text-start text-xs {cap.available ? 'hover:border-border' : 'opacity-60'}" disabled={!cap.available} onclick={() => dispatch({ type: "destination", destination: dest })} data-testid="publish-dest-{dest}">
              <span class="flex items-center gap-1.5 font-medium"><Icon name={DEST_ICON[dest]} size={14} />{i18n.t(`connectors.dest.${dest}`)}</span>
              {#if cap.reasonKey}<span class="text-2xs text-muted">{i18n.t(cap.reasonKey as "connectors.publish.forgeUnavailable")}</span>{/if}
            </button>
          {/each}
        </div>
        <button type="button" class="btn btn-sm btn-ghost self-start" onclick={() => dispatch({ type: "back" })} data-testid="publish-back-choose">{i18n.t("common.back")}</button>
      {:else if (flow.step === "preview" || flow.step === "publishing") && selectedDoc && flow.destination}
        {#if flow.destination === "linear"}
          <label class="flex items-center gap-2 text-xs"><span class="text-muted">{i18n.t("connectors.publish.linearProject")}</span><input {...plainText} class="field !h-7 !w-56 font-mono" bind:value={linearProject} data-testid="publish-linear-project" /></label>
        {/if}
        <div class="rounded-lg border border-line bg-bg font-mono text-2xs leading-5" data-testid="publish-preview" dir="ltr">
          {#each preview as line, i (i)}
            <div class="flex {line.kind === 'add' ? 'bg-ok/10' : ''}"><span class="w-5 shrink-0 text-center text-faint select-none">{line.kind === "add" ? "+" : ""}</span><span class="min-w-0 flex-1 pe-3 break-all whitespace-pre-wrap">{line.text}</span></div>
          {/each}
        </div>
        <p class="text-2xs text-muted">{i18n.t("connectors.publish.redacted")}</p>
        {#if selectedDoc && containsSecrets(selectedDoc)}<p class="text-2xs text-warn" role="alert" data-testid="publish-blocked">{i18n.t("connectors.publish.blocked")}</p>{/if}
        <label class="flex items-start gap-2 text-xs">
          <input type="checkbox" class="mt-0.5" checked={flow.confirmed} onchange={(e) => dispatch({ type: "confirm", confirmed: e.currentTarget.checked })} data-testid="publish-confirm" />
          {i18n.t("connectors.publish.confirm", { destination: i18n.t(`connectors.dest.${flow.destination}`) })}
        </label>
        <div class="flex gap-2">
          <button type="button" class="btn btn-sm btn-ghost" onclick={() => dispatch({ type: "back" })} data-testid="publish-back">{i18n.t("common.back")}</button>
          <button type="button" class="btn btn-sm btn-primary" disabled={!flow.confirmed || flow.step === "publishing" || (selectedDoc !== null && containsSecrets(selectedDoc))} onclick={() => void publish()} data-testid="publish-go">
            <Icon name="upload" size={13} />{flow.step === "publishing" ? i18n.t("connectors.publish.publishing") : i18n.t("connectors.publish.go")}
          </button>
        </div>
      {:else if flow.step === "receipt" && flow.receipt}
        <div class="card flex flex-col gap-1 p-3 text-xs" role="status" data-testid="publish-receipt">
          <p class="flex items-center gap-1.5 font-semibold text-ok"><Icon name="checkCircle" size={14} />{i18n.t("connectors.publish.receipt")}</p>
          <p>{i18n.t("connectors.publish.receiptBody", { destination: i18n.t(`connectors.dest.${flow.receipt.destination}`), status: flow.receipt.status, reference: flow.receipt.reference, time: i18n.time(flow.receipt.at) })}</p>
          <div class="mt-1 flex gap-2">
            {#if flow.receipt.destination === "reading_room"}<button type="button" class="btn btn-sm" onclick={() => ui.openView("inbox")} data-testid="publish-open-reading">{i18n.t("connectors.publish.openReadingRoom")}</button>{/if}
            <button type="button" class="btn btn-sm btn-ghost" onclick={() => dispatch({ type: "reset" })} data-testid="publish-another">{i18n.t("connectors.publish.another")}</button>
          </div>
        </div>
      {:else if flow.step === "error"}
        <p class="rounded-lg border border-danger/40 bg-danger/10 px-3 py-2 text-xs text-danger" role="alert" data-testid="publish-error">{flow.error}</p>
        <button type="button" class="btn btn-sm self-start" onclick={() => dispatch({ type: "back" })} data-testid="publish-recover">{i18n.t("connectors.publish.recover")}</button>
      {/if}
    </section>
  {/if}
</div>

<ConnectorConnectDialog
  open={connectModal !== null}
  catalogId={connectModal?.catalogId ?? null}
  reconnectAccount={connectModal?.reconnectAccount ?? null}
  onClose={() => (connectModal = null)}
  onConnected={() => loadAccounts()}
/>
