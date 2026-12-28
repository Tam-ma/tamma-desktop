<!--
  In-app connector setup & reconnect dialog.
  Uses bits-ui Dialog for initial focus, focus containment, Escape dismissal, and focus restoration.
  Step 1: verify and store credentials in the local connector vault (either via explicit-consent
  `gh` CLI sign-in on GitHub or by pasting a token/API key).
  Step 2: show "Signed in as …", discover repos/projects to sync, and run "Sync now".
-->
<script lang="ts">
  import { plainText } from "../../text-entry";
  import { Dialog } from "bits-ui";
  import { untrack } from "svelte";
  import {
    catalogEntry,
    normalizeResources,
    repoSlugFromRemoteUrl,
    sanitizeConnectorError,
    type ConnectorAccount,
    type ConnectorCatalogId,
    type ConnectorResource,
  } from "../../connectors/model";
  import { i18n } from "../../i18n/i18n.svelte";
  import { arr, obj, s, type DaemonOp } from "../../ipc/daemon-ops";
  import type { GhCliStatus } from "../../ipc/types";
  import { openExternal } from "../../shell/open-external";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import { missingToolFromError, type SystemToolId } from "../../tools/install-links";
  import Icon from "../primitives/Icon.svelte";
  import ToolInstallHelp from "../tools/ToolInstallHelp.svelte";

  let {
    open = false,
    catalogId = null,
    reconnectAccount = null,
    onClose,
    onConnected,
  }: {
    open: boolean;
    catalogId: ConnectorCatalogId | null;
    reconnectAccount?: ConnectorAccount | null;
    onClose: () => void;
    onConnected: () => Promise<void> | void;
  } = $props();

  const item = $derived(catalogEntry(catalogId ?? "github"));
  const call = (op: DaemonOp) => daemon.request("daemon_call", { op });

  let step = $state<"credentials" | "connected">("credentials");
  let host = $state("");
  let username = $state("");
  let secret = $state("");
  let busy = $state(false);
  let error = $state<string | null>(null);
  let missingTool = $state<SystemToolId | null>(null);

  // GitHub CLI (`gh`) detection & explicit-consent prompt
  let ghStatus = $state<GhCliStatus | null>(null);
  let checkingGh = $state(false);
  let ghConfirmOpen = $state(false);

  // Step 2: connected identity + repo/project picker + immediate sync
  let boundAccountId = $state("");
  let boundLogin = $state("");
  let boundHost = $state("");
  let resources = $state<ConnectorResource[]>([]);
  let loadingResources = $state(false);
  let resourcesWarning = $state<string | null>(null);
  let selectedResources = $state<string[]>([]);
  let resourceQuery = $state("");
  let projectRepoIds = $state<string[]>([]);
  let projectRepoDetectionSucceeded = $state(false);
  let customResource = $state("");
  let syncing = $state(false);
  let syncSummary = $state<string | null>(null);
  let syncError = $state<string | null>(null);

  const filteredResources = $derived.by(() => {
    const q = resourceQuery.trim().toLowerCase();
    if (!q) return resources;
    return resources.filter(
      (r) => r.label.toLowerCase().includes(q) || (r.description?.toLowerCase().includes(q) ?? false),
    );
  });

  function isProjectResource(id: string): boolean {
    return projectRepoIds.includes(id.toLowerCase());
  }

  $effect(() => {
    const isOpen = open;
    const activeCatalog = catalogId;
    const entry = item;
    const acct = reconnectAccount;
    untrack(() => {
      if (!isOpen || !activeCatalog) {
        secret = "";
        return;
      }
      step = "credentials";
      host = acct?.host || entry.defaultHost || "";
      username = acct?.username || "";
      secret = "";
      error = null;
      missingTool = null;
      ghConfirmOpen = false;
      ghStatus = null;
      boundAccountId = "";
      boundLogin = "";
      boundHost = "";
      resources = [];
      loadingResources = false;
      resourcesWarning = null;
      selectedResources = [];
      resourceQuery = "";
      projectRepoIds = [];
      projectRepoDetectionSucceeded = false;
      customResource = "";
      syncing = false;
      syncSummary = null;
      syncError = null;
      if (entry.supportsGhCli) {
        void checkGhCli();
      }
    });
    return () => {
      secret = "";
    };
  });

  async function checkGhCli(): Promise<void> {
    checkingGh = true;
    try {
      ghStatus = await daemon.request("gh_cli_status", { host: "github.com" });
    } catch {
      ghStatus = null;
    } finally {
      checkingGh = false;
    }
  }

  function friendlyConnectError(e: unknown, submitted?: string): string {
    const code = obj(e)["code"];
    if (code === "CONNECTOR.AUTH.EXPIRED") {
      return `${item.name} rejected that token. Check that it is valid and has not expired.`;
    }
    if (code === "CONNECTOR.OFFLINE") {
      return `Couldn't reach ${item.name}. Check the server address and your internet connection.`;
    }
    if (code === "CONNECTOR.SCOPE.DENIED") {
      return `That token doesn't have the permissions ${item.name} requires.`;
    }
    if (code === "CONNECTOR.THROTTLED") {
      return i18n.t("connectors.throttled", { provider: item.name });
    }
    return sanitizeConnectorError(e, submitted);
  }

  function formatSyncReportFailure(code: unknown, resource: string, rawMessage: unknown): string {
    if (code === "CONNECTOR.OFFLINE") return i18n.t("connectors.unreachable", { provider: item.name });
    if (code === "CONNECTOR.AUTH.EXPIRED") return i18n.t("connectors.reconnect", { provider: item.name });
    if (code === "CONNECTOR.THROTTLED") return i18n.t("connectors.throttled", { provider: item.name });
    if (typeof rawMessage === "string" && rawMessage.trim()) {
      return sanitizeConnectorError(rawMessage);
    }
    return i18n.t("connectors.partial", { resource });
  }

  async function finishBind(raw: unknown): Promise<void> {
    const acct = obj(obj(raw)["account"]);
    const id = s(acct["account_id"]);
    const login = s(obj(acct["principal"])["login"], id);
    const resolvedHost = s(acct["host"], host || item.defaultHost || "");
    boundAccountId = id;
    boundLogin = login;
    boundHost = resolvedHost;
    secret = "";
    step = "connected";
    await onConnected();
    await loadResources(id);
  }

  async function loadProjectRepoIds(): Promise<{ ids: string[]; ok: boolean }> {
    const activeProjectId = daemon.activeProject?.id;
    if (!activeProjectId || item.kind === "linear" || item.kind === "jira") {
      return { ids: [], ok: false };
    }
    const expectedHost = (boundHost || item.defaultHost || "").toLowerCase();
    const found = new Set<string>();
    let reposOk = false;
    let confirmedOk = false;
    try {
      const raw = obj(await call({ op: "project_repos_list", project_id: activeProjectId }));
      for (const entry of arr(raw["repos"])) {
        const r = obj(entry);
        if (s(r["state"], "active") === "excluded") continue;
        const slug = repoSlugFromRemoteUrl(s(r["remote_url"]), expectedHost || undefined);
        if (slug) found.add(`repo:${slug.toLowerCase()}`);
      }
      reposOk = true;
    } catch {
      // Best-effort: older mocks or non-git projects may not have discovered repos.
    }
    try {
      const raw = obj(await call({ op: "connector_project_repo_get", project_id: activeProjectId }));
      const confirmed = obj(raw["confirmed"]);
      const repo = s(confirmed["repo"]);
      const confirmedHost = s(confirmed["host"]).toLowerCase();
      if (repo && (!expectedHost || !confirmedHost || confirmedHost === expectedHost)) {
        found.add(`repo:${repo.toLowerCase()}`);
      }
      confirmedOk = true;
    } catch {
      // Best-effort.
    }
    return { ids: [...found], ok: reposOk && confirmedOk };
  }

  async function loadResources(accountId: string): Promise<void> {
    loadingResources = true;
    resourcesWarning = null;
    syncError = null;
    resourceQuery = "";
    try {
      const [rawResources, detected] = await Promise.all([
        call({ op: "connector_account_resources", account_id: accountId }),
        loadProjectRepoIds(),
      ]);
      const list = normalizeResources(rawResources);
      const suggestedSet = new Set(detected.ids);
      projectRepoIds = detected.ids;
      projectRepoDetectionSucceeded = detected.ok;
      // Put the open project's own repository first; leave everything unchecked by default
      // (except Linear's single workspace resource) so nothing is synced by accident.
      resources = [
        ...list.filter((r) => suggestedSet.has(r.id.toLowerCase())),
        ...list.filter((r) => !suggestedSet.has(r.id.toLowerCase())),
      ];
      selectedResources = item.kind === "linear" && resources.length > 0 ? [resources[0]!.id] : [];
    } catch (e) {
      resourcesWarning = friendlyConnectError(e);
      projectRepoIds = [];
      projectRepoDetectionSucceeded = false;
      if (item.kind === "linear") {
        resources = [
          {
            id: "linear",
            label: "All Linear teams & projects",
            kind: "linear",
            description: null,
          },
        ];
        selectedResources = ["linear"];
      } else {
        resources = [];
        selectedResources = [];
      }
    } finally {
      loadingResources = false;
    }
  }

  async function connectWithGhCli(): Promise<void> {
    busy = true;
    error = null;
    missingTool = null;
    try {
      const raw = await daemon.request("connector_connect_gh_cli", {
        confirmed: true,
        host: "github.com",
        ...(reconnectAccount ? { accountId: reconnectAccount.id } : {}),
      });
      ghConfirmOpen = false;
      await finishBind(raw);
    } catch (e) {
      error = friendlyConnectError(e);
      missingTool = missingToolFromError(e);
      if (obj(e)["code"] === "CONNECTOR.CLEANUP_FAILED") {
        void onConnected();
      }
    } finally {
      busy = false;
    }
  }

  async function connectWithToken(event: Event): Promise<void> {
    event.preventDefault();
    const trimmedSecret = secret.trim();
    const trimmedHost = host.trim();
    const trimmedUser = username.trim();
    if (item.hostRequired && !trimmedHost) {
      error = `Enter your ${item.hostLabel ?? "server URL"} first.`;
      return;
    }
    if (item.needsUsername && !trimmedUser) {
      error = "Enter your account email first.";
      return;
    }
    if (!trimmedSecret) {
      error = `Paste your ${item.tokenLabel.toLowerCase()} first.`;
      return;
    }
    busy = true;
    error = null;
    missingTool = null;
    try {
      const raw = await call({
        op: "connector_account_bind",
        ...(reconnectAccount ? { account_id: reconnectAccount.id } : {}),
        kind: item.kind,
        ...(trimmedHost ? { host: trimmedHost } : {}),
        ...(trimmedUser ? { username: trimmedUser } : {}),
        credential_kind: "pat",
        secret: trimmedSecret,
        scopes: [...item.defaultScopes],
      });
      await finishBind(raw);
    } catch (e) {
      error = friendlyConnectError(e, trimmedSecret);
      if (obj(e)["code"] === "CONNECTOR.CLEANUP_FAILED") {
        void onConnected();
      }
    } finally {
      busy = false;
    }
  }

  async function openTokenPage(): Promise<void> {
    if (!item.tokenUrl) return;
    try {
      await openExternal(item.tokenUrl);
    } catch (e) {
      error = sanitizeConnectorError(e);
    }
  }

  function toggleResource(id: string): void {
    if (selectedResources.includes(id)) {
      selectedResources = selectedResources.filter((r) => r !== id);
    } else {
      selectedResources = [...selectedResources, id];
    }
  }

  function resolveManualResource(raw: string): string | null {
    const trimmed = raw.trim();
    if (!trimmed) return null;
    if (trimmed === "linear" || trimmed.startsWith("repo:") || trimmed.startsWith("jira_project:") || trimmed.startsWith("github_project:")) {
      return trimmed;
    }
    return item.manualResourcePrefix ? `${item.manualResourcePrefix}${trimmed}` : trimmed;
  }

  async function runInitialSync(): Promise<void> {
    const manual = resolveManualResource(customResource);
    const targets = [...new Set([...selectedResources, ...(manual ? [manual] : [])])];
    if (targets.length === 0) {
      syncError = "Choose at least one repository or project to sync.";
      return;
    }
    syncing = true;
    syncError = null;
    syncSummary = null;
    let completed = 0;
    const partialErrors: string[] = [];
    const activeProjectId = daemon.activeProject?.id ?? null;
    try {
      for (const resource of targets) {
        if (activeProjectId && resource.startsWith("repo:")) {
          const slug = resource.slice(5);
          const shouldConfirm =
            isProjectResource(resource) ||
            (projectRepoDetectionSucceeded && projectRepoIds.length === 0 && targets.length === 1);
          if (shouldConfirm) {
            const matched = resources.find((r) => r.id.toLowerCase() === resource.toLowerCase());
            await call({
              op: "connector_project_repo_confirm",
              project_id: activeProjectId,
              host: boundHost || item.defaultHost || "github.com",
              repo: slug,
              ...(matched?.repoId ? { repo_id: matched.repoId } : {}),
            });
          }
        }
        const report = obj(
          await call({
            op: "connector_sync_run",
            account_id: boundAccountId,
            resource,
            ...(activeProjectId && resource.startsWith("repo:") ? { project_id: activeProjectId } : {}),
          }),
        );
        if (report["partial"] === true) {
          const first = obj(arr(report["errors"])[0]);
          partialErrors.push(formatSyncReportFailure(first["code"], resource, first["message"]));
        } else {
          completed += 1;
        }
      }
      await onConnected();
      if (partialErrors.length > 0) {
        syncError = partialErrors.join(" ");
        syncSummary = completed > 0 ? `Synced ${completed} of ${targets.length} items.` : null;
        ui.notice = { level: "error", message: syncError };
      } else {
        syncSummary = targets.length === 1 ? `Synced ${targets[0]}.` : `Synced ${targets.length} items.`;
        ui.notice = { level: "info", message: syncSummary };
        close();
      }
    } catch (e) {
      syncError = friendlyConnectError(e);
      ui.notice = { level: "error", message: syncError };
    } finally {
      syncing = false;
    }
  }

  function close(): void {
    secret = "";
    onClose();
  }

  function handleOpenChange(next: boolean): void {
    if (!next && !busy && !syncing) {
      close();
    }
  }
</script>

<Dialog.Root {open} onOpenChange={handleOpenChange}>
  <Dialog.Portal>
    <Dialog.Overlay class="fixed inset-0 z-40 bg-scrim" />
    <Dialog.Content
      escapeKeydownBehavior={busy || syncing ? "ignore" : "close"}
      interactOutsideBehavior={busy || syncing ? "ignore" : "close"}
      class="pop-surface fixed top-1/2 left-1/2 z-50 flex max-h-[85vh] w-full max-w-lg -translate-x-1/2 -translate-y-1/2 flex-col gap-4 overflow-y-auto p-5"
      data-testid="connector-connect-dialog"
    >
      {#if catalogId}
        <div class="flex items-start justify-between gap-3">
          <div>
            <Dialog.Title class="text-sm font-semibold">
              {reconnectAccount ? `Reconnect ${item.name}` : `Connect ${item.name}`}
            </Dialog.Title>
            <Dialog.Description class="mt-0.5 text-xs text-muted">{item.description}</Dialog.Description>
          </div>
          <Dialog.Close class="icon-btn -m-1 !size-7" aria-label="Close" disabled={busy || syncing}>
            <Icon name="x" size={14} />
          </Dialog.Close>
        </div>

        {#if step === "credentials"}
          {#if item.supportsGhCli && ghStatus?.loggedIn}
            <div class="card flex flex-col gap-2.5 p-3.5 text-xs">
              <div class="flex items-center justify-between gap-2">
                <div>
                  <p class="font-medium text-fg">GitHub CLI sign-in detected</p>
                  <p class="text-muted">
                    {ghStatus.login ? `Signed in as ${ghStatus.login} in GitHub CLI.` : "You are already signed in with GitHub CLI."}
                  </p>
                </div>
                {#if !ghConfirmOpen}
                  <button data-testid="connector-gh-cli"
                    type="button"
                    class="btn btn-sm btn-primary shrink-0"
                    disabled={busy}
                    onclick={() => (ghConfirmOpen = true)}
                  >
                    Use your GitHub CLI sign-in
                  </button>
                {/if}
              </div>

              {#if ghConfirmOpen}
                <div class="rounded-lg border border-line bg-surface-2 p-3" data-testid="gh-cli-confirm">
                  <p class="font-medium text-fg">Read your GitHub CLI sign-in?</p>
                  <p class="mt-1 text-muted">
                    Tamma will read your current GitHub CLI token once and save it in a local file in Tamma’s credential folder. Tamma restricts file access to the owner using Windows access controls or macOS and Linux file permissions. It is never shown or logged.
                  </p>
                  <div class="mt-2.5 flex items-center gap-2">
                    <button data-testid="connector-gh-cli-confirm"
                      type="button"
                      class="btn btn-sm btn-primary"
                      disabled={busy}
                      onclick={() => void connectWithGhCli()}
                    >
                      {busy ? "Connecting…" : "Allow & connect"}
                    </button>
                    <button data-testid="connector-gh-cli-cancel"
                      type="button"
                      class="btn btn-sm btn-ghost"
                      disabled={busy}
                      onclick={() => (ghConfirmOpen = false)}
                    >
                      Cancel
                    </button>
                  </div>
                </div>
              {/if}
            </div>
          {:else if item.supportsGhCli && ghStatus && !ghStatus.available}
            <div class="card flex flex-col gap-2 p-3.5 text-xs" data-testid="gh-cli-not-found">
              <div class="flex items-start justify-between gap-2">
                <div>
                  <p class="font-medium text-fg">{i18n.t("tool.install.ghNotFound")}</p>
                  <p class="text-muted">{i18n.t("tool.install.ghOptional")}</p>
                </div>
                <button
                  type="button"
                  class="btn btn-sm btn-ghost shrink-0"
                  disabled={checkingGh}
                  data-testid="connector-gh-cli-refresh"
                  onclick={() => void checkGhCli()}
                >
                  <Icon name="refresh" size={11} />{i18n.t("provider.tool.checkAgain")}
                </button>
              </div>
              <ToolInstallHelp tool="gh" compact />
            </div>
          {/if}

          <form class="flex flex-col gap-3 text-xs" onsubmit={connectWithToken}>
            {#if item.hostEditable}
              <label class="flex flex-col gap-1">
                <span class="font-medium">{item.hostLabel ?? "Server URL"}</span>
                <input {...plainText} data-testid="connector-host-input"
                  type="text"
                  class="field h-8 font-mono text-xs"
                  placeholder={item.hostPlaceholder}
                  bind:value={host}
                  autocomplete="off"
                />
              </label>
            {/if}

            {#if item.needsUsername}
              <label class="flex flex-col gap-1">
                <span class="font-medium">Email</span>
                <input {...plainText} data-testid="connector-username-input"
                  type="email"
                  class="field h-8 text-xs"
                  placeholder="you@company.com"
                  bind:value={username}
                  autocomplete="off"
                />
              </label>
            {/if}

            <div class="flex flex-col gap-1">
              <div class="flex items-center justify-between gap-2">
                <label for="connector-secret-input" class="font-medium">{item.tokenLabel}</label>
                {#if item.tokenUrl && item.tokenLinkLabel}
                  <button data-testid="connector-token-page"
                    type="button"
                    class="inline-flex items-center gap-1 font-normal text-accent underline underline-offset-2"
                    onclick={() => void openTokenPage()}
                  >
                    {item.tokenLinkLabel}
                    <Icon name="external" size={11} />
                  </button>
                {/if}
              </div>
              <input {...plainText} data-testid="connector-secret-input"
                id="connector-secret-input"
                type="password"
                class="field h-8 font-mono text-xs"
                placeholder={item.tokenPlaceholder}
                bind:value={secret}
                autocomplete="off"
              />
            </div>

            <div class="rounded-lg bg-surface-2 px-3 py-2.5 text-2xs text-muted">
              <p class="font-medium text-fg">{item.scopesSummary}</p>
              {#if item.permissions.length > 0}
                <ul class="mt-1 list-disc space-y-0.5 ps-4">
                  {#each item.permissions as perm (perm)}
                    <li>{perm}</li>
                  {/each}
                </ul>
              {/if}
            </div>

            {#if error}
              <p class="rounded-lg border border-danger/40 bg-danger/10 px-3 py-2 text-xs text-danger" role="alert">
                {error}
              </p>
              {#if missingTool}<ToolInstallHelp tool={missingTool} compact />{/if}
            {/if}

            <div class="flex items-center justify-end gap-2 pt-1">
              <button data-testid="connector-dialog-cancel" type="button" class="btn btn-sm btn-ghost" disabled={busy} onclick={close}>Cancel</button>
              <button data-testid="connector-dialog-submit" type="submit" class="btn btn-sm btn-primary" disabled={busy}>
                {busy ? "Testing connection…" : "Connect account"}
              </button>
            </div>
          </form>
        {:else}
          <div class="flex flex-col gap-3 text-xs">
            <div
              class="flex items-center gap-2 rounded-lg border border-ok/40 bg-ok/10 px-3 py-2.5 text-ok"
              role="status"
              data-testid="connect-signed-in"
            >
              <Icon name="checkCircle" size={15} />
              <span class="font-medium">
                {i18n.t("connectors.signedInAs", { login: boundLogin })}
                {#if boundHost && boundHost !== "github.com" && boundHost !== "linear.app"}
                  <span class="font-normal text-muted"> · {boundHost}</span>
                {/if}
              </span>
            </div>

            <div class="flex flex-col gap-2">
              <p class="font-medium">Choose what to sync</p>
              {#if resourcesWarning}
                <p class="rounded-lg border border-warn/40 bg-warn/10 px-3 py-2 text-xs text-warn" role="alert">
                  {resourcesWarning}
                </p>
              {/if}
              {#if loadingResources}
                <p class="text-muted" role="status">Loading repositories and projects…</p>
              {:else if resources.length > 0}
                {#if item.kind !== "linear"}
                  <input {...plainText} data-testid="connector-resource-search"
                    type="search"
                    class="field h-8 text-xs"
                    aria-label={i18n.t("connectors.searchPlaceholder")}
                    placeholder={i18n.t("connectors.searchPlaceholder")}
                    bind:value={resourceQuery}
                    autocomplete="off"
                  />
                {/if}
                {#if filteredResources.length > 0}
                  <ul class="max-h-44 space-y-1 overflow-y-auto rounded-lg border border-line bg-surface-2 p-2">
                    {#each filteredResources as r (r.id)}
                      <li>
                        <label class="flex cursor-pointer items-start gap-2 rounded px-1.5 py-1 hover:bg-hover">
                          <input data-testid="connector-resource-{r.id}"
                            type="checkbox"
                            class="mt-0.5"
                            checked={selectedResources.includes(r.id)}
                            onchange={() => toggleResource(r.id)}
                          />
                          <span class="min-w-0 flex-1">
                            <span class="flex items-center gap-1.5 font-medium text-fg">
                              <span class="truncate">{r.label}</span>
                              {#if isProjectResource(r.id)}
                                <span class="chip !h-4 shrink-0 text-2xs text-accent" data-testid="connector-resource-project-badge">
                                  {i18n.t("connectors.thisProject")}
                                </span>
                              {/if}
                            </span>
                            {#if r.description}<span class="block truncate text-2xs text-muted">{r.description}</span>{/if}
                          </span>
                        </label>
                      </li>
                    {/each}
                  </ul>
                {:else}
                  <p class="rounded-lg border border-line bg-surface-2 px-3 py-2 text-xs text-muted" data-testid="connector-resource-no-match">
                    {i18n.t("connectors.noMatchingResources")}
                  </p>
                {/if}
              {/if}

              {#if item.kind !== "linear"}
                <label class="flex flex-col gap-1">
                  <span class="text-2xs text-muted">Or enter a {item.kind === "jira" ? "Jira project key" : "repository"} manually</span>
                  <input {...plainText} data-testid="connector-custom-resource"
                    type="text"
                    class="field h-8 font-mono text-xs"
                    placeholder={item.manualResourceHint}
                    bind:value={customResource}
                    autocomplete="off"
                  />
                </label>
              {/if}
            </div>

            {#if syncSummary}
              <p class="rounded-lg bg-surface-2 px-3 py-2 text-xs text-ok" role="status">{syncSummary}</p>
            {/if}
            {#if syncError}
              <p class="rounded-lg border border-danger/40 bg-danger/10 px-3 py-2 text-xs text-danger" role="alert">{syncError}</p>
            {/if}

            <div class="flex items-center justify-end gap-2 pt-1">
              <button data-testid="connector-sync-cancel" type="button" class="btn btn-sm btn-ghost" disabled={syncing} onclick={close}>Done</button>
              <button data-testid="connector-sync-start"
                type="button"
                class="btn btn-sm btn-primary"
                disabled={syncing || (selectedResources.length === 0 && !customResource.trim())}
                onclick={() => void runInitialSync()}
              >
                {syncing ? i18n.t("connectors.syncing") : i18n.t("connectors.syncNow")}
              </button>
            </div>
          </div>
        {/if}
      {/if}
    </Dialog.Content>
  </Dialog.Portal>
</Dialog.Root>
