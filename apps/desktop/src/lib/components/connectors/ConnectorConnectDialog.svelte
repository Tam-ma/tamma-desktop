<!--
  In-app connector setup & reconnect dialog.
  Step 1: verify and store credentials in the connector vault (either via explicit-consent
  `gh` CLI sign-in on GitHub or by pasting a token/API key).
  Step 2: show "Signed in as …", discover repos/projects to sync, and run "Sync now".
-->
<script lang="ts">
  import { untrack } from "svelte";
  import {
    catalogEntry,
    normalizeResources,
    sanitizeConnectorError,
    type ConnectorAccount,
    type ConnectorCatalogId,
    type ConnectorResource,
  } from "../../connectors/model";
  import { i18n } from "../../i18n/i18n.svelte";
  import { obj, s, type DaemonOp } from "../../ipc/daemon-ops";
  import type { GhCliStatus } from "../../ipc/types";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import Icon from "../primitives/Icon.svelte";

  let {
    catalogId,
    reconnectAccount = null,
    onClose,
    onConnected,
  }: {
    catalogId: ConnectorCatalogId;
    reconnectAccount?: ConnectorAccount | null;
    onClose: () => void;
    onConnected: () => Promise<void> | void;
  } = $props();

  const item = $derived(catalogEntry(catalogId));
  const call = (op: DaemonOp) => daemon.request("daemon_call", { op });

  let step = $state<"credentials" | "connected">("credentials");
  let host = $state("");
  let username = $state("");
  let secret = $state("");
  let busy = $state(false);
  let error = $state<string | null>(null);

  // GitHub CLI (`gh`) detection & explicit-consent prompt
  let ghStatus = $state<GhCliStatus | null>(null);
  let ghConfirmOpen = $state(false);

  // Step 2: connected identity + repo/project picker + immediate sync
  let boundAccountId = $state("");
  let boundLogin = $state("");
  let boundHost = $state("");
  let resources = $state<ConnectorResource[]>([]);
  let loadingResources = $state(false);
  let selectedResources = $state<string[]>([]);
  let customResource = $state("");
  let syncing = $state(false);
  let syncSummary = $state<string | null>(null);
  let syncError = $state<string | null>(null);

  $effect(() => {
    const entry = item;
    const acct = reconnectAccount;
    untrack(() => {
      host = acct?.host || entry.defaultHost || "";
      username = acct?.username || "";
      secret = "";
      error = null;
      ghConfirmOpen = false;
      ghStatus = null;
      if (entry.supportsGhCli) {
        void checkGhCli();
      }
    });
    return () => {
      secret = "";
    };
  });

  async function checkGhCli(): Promise<void> {
    try {
      ghStatus = await daemon.request("gh_cli_status", { host: "github.com" });
    } catch {
      ghStatus = null;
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
    return sanitizeConnectorError(e, submitted);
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

  async function loadResources(accountId: string): Promise<void> {
    loadingResources = true;
    syncError = null;
    try {
      const list = normalizeResources(await call({ op: "connector_account_resources", account_id: accountId }));
      resources = list;
      if (list.length > 0) {
        selectedResources = [list[0]!.id];
      }
    } catch {
      resources = [];
    } finally {
      loadingResources = false;
    }
  }

  async function connectWithGhCli(): Promise<void> {
    busy = true;
    error = null;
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
    } finally {
      busy = false;
    }
  }

  async function openTokenPage(): Promise<void> {
    if (!item.tokenUrl) return;
    try {
      await daemon.request("open_externally", { target: { kind: "url", url: item.tokenUrl } });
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
    try {
      for (const resource of targets) {
        await call({ op: "connector_sync_run", account_id: boundAccountId, resource });
      }
      syncSummary = targets.length === 1 ? `Synced ${targets[0]}.` : `Synced ${targets.length} items.`;
      ui.notice = { level: "info", message: syncSummary };
      await onConnected();
    } catch (e) {
      syncError = friendlyConnectError(e);
    } finally {
      syncing = false;
    }
  }

  function close(): void {
    secret = "";
    onClose();
  }
</script>

<div class="fixed inset-0 z-50 flex items-center justify-center bg-scrim p-4" role="presentation">
  <div
    class="pop-surface flex max-h-[85vh] w-full max-w-lg flex-col gap-4 overflow-y-auto p-5"
    role="dialog"
    aria-modal="true"
    aria-labelledby="connect-dialog-title"
    data-testid="connector-connect-dialog"
  >
    <div class="flex items-start justify-between gap-3">
      <div>
        <h3 id="connect-dialog-title" class="text-sm font-semibold">
          {reconnectAccount ? `Reconnect ${item.name}` : `Connect ${item.name}`}
        </h3>
        <p class="mt-0.5 text-xs text-muted">{item.description}</p>
      </div>
      <button type="button" class="icon-btn -m-1 !size-7" aria-label="Close" onclick={close}>
        <Icon name="x" size={14} />
      </button>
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
              <button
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
                Tamma will read your current GitHub CLI token once and save it directly in Tamma's encrypted connector vault. It is never shown or logged.
              </p>
              <div class="mt-2.5 flex items-center gap-2">
                <button
                  type="button"
                  class="btn btn-sm btn-primary"
                  disabled={busy}
                  onclick={() => void connectWithGhCli()}
                >
                  {busy ? "Connecting…" : "Allow & connect"}
                </button>
                <button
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
      {/if}

      <form class="flex flex-col gap-3 text-xs" onsubmit={connectWithToken}>
        {#if item.hostEditable}
          <label class="flex flex-col gap-1">
            <span class="font-medium">{item.hostLabel ?? "Server URL"}</span>
            <input
              type="text"
              class="field h-8 font-mono text-xs"
              placeholder={item.hostPlaceholder}
              bind:value={host}
              autocomplete="off"
              spellcheck="false"
            />
          </label>
        {/if}

        {#if item.needsUsername}
          <label class="flex flex-col gap-1">
            <span class="font-medium">Email</span>
            <input
              type="email"
              class="field h-8 text-xs"
              placeholder="you@company.com"
              bind:value={username}
              autocomplete="off"
              spellcheck="false"
            />
          </label>
        {/if}

        <div class="flex flex-col gap-1">
          <div class="flex items-center justify-between gap-2">
            <label for="connector-secret-input" class="font-medium">{item.tokenLabel}</label>
            {#if item.tokenUrl && item.tokenLinkLabel}
              <button
                type="button"
                class="inline-flex items-center gap-1 font-normal text-accent underline underline-offset-2"
                onclick={() => void openTokenPage()}
              >
                {item.tokenLinkLabel}
                <Icon name="external" size={11} />
              </button>
            {/if}
          </div>
          <input
            id="connector-secret-input"
            type="password"
            class="field h-8 font-mono text-xs"
            placeholder={item.tokenPlaceholder}
            bind:value={secret}
            autocomplete="off"
            spellcheck="false"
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
        {/if}

        <div class="flex items-center justify-end gap-2 pt-1">
          <button type="button" class="btn btn-sm btn-ghost" disabled={busy} onclick={close}>Cancel</button>
          <button type="submit" class="btn btn-sm btn-primary" disabled={busy}>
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
          {#if loadingResources}
            <p class="text-muted" role="status">Loading repositories and projects…</p>
          {:else if resources.length > 0}
            <ul class="max-h-44 space-y-1 overflow-y-auto rounded-lg border border-line bg-surface-2 p-2">
              {#each resources as r (r.id)}
                <li>
                  <label class="flex cursor-pointer items-start gap-2 rounded px-1.5 py-1 hover:bg-hover">
                    <input
                      type="checkbox"
                      class="mt-0.5"
                      checked={selectedResources.includes(r.id)}
                      onchange={() => toggleResource(r.id)}
                    />
                    <span class="min-w-0 flex-1">
                      <span class="block font-medium text-fg">{r.label}</span>
                      {#if r.description}<span class="block truncate text-2xs text-muted">{r.description}</span>{/if}
                    </span>
                  </label>
                </li>
              {/each}
            </ul>
          {/if}

          {#if item.kind !== "linear"}
            <label class="flex flex-col gap-1">
              <span class="text-2xs text-muted">Or enter a {item.kind === "jira" ? "Jira project key" : "repository"} manually</span>
              <input
                type="text"
                class="field h-8 font-mono text-xs"
                placeholder={item.manualResourceHint}
                bind:value={customResource}
                autocomplete="off"
                spellcheck="false"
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
          <button type="button" class="btn btn-sm btn-ghost" onclick={close}>Done</button>
          <button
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
  </div>
</div>
