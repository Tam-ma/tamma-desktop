<!--
  Settings → Connectors → MCP servers: the MCP servers the person adds to Tamma.

  Agents reach them only through Tamma's own `tamma` server; each call is decided by the
  turn's approvals. A harness never sees a server's command, address, variables, headers or
  keys. A value marked secret goes to the daemon once and becomes a secret reference: saved to
  this computer's keychain, or pointing at the person's own keychain item or 1Password item.
  The daemon never sends a secret back; this page shows only where each one is kept.
-->
<script lang="ts">
  import { plainText } from "../../text-entry";
  import { onDestroy } from "svelte";
  import { announcer } from "../../a11y/announcer.svelte";
  import {
    draftFromServer,
    draftProblem,
    draftToWire,
    emptyDraft,
    emptySlot,
    mcpAuthorizeUrl,
    modeForName,
    normalizeImportResult,
    normalizeMcpServer,
    normalizeMcpServers,
    normalizeTools,
    prepareImport,
    typedValues,
    type ImportPreview,
    type McpDraft,
    type McpKind,
    type McpServerList,
    type McpServerView,
    type McpSlotView,
    type SlotDraft,
    type SlotMode,
  } from "../../connectors/mcp-servers";
  import { sanitizeConnectorError } from "../../connectors/model";
  import { i18n } from "../../i18n/i18n.svelte";
  import type { MessageKey } from "../../i18n/catalog.en";
  import type { DaemonOp } from "../../ipc/daemon-ops";
  import { keyStoreReady, NO_KEY_STORE_NOTE } from "../../secrets/secrets";
  import { openExternal } from "../../shell/open-external";
  import { daemon } from "../../stores/daemon.svelte";
  import Icon from "../primitives/Icon.svelte";

  /** How often the page asks whether a browser sign-in has finished. */
  const POLL_MS = 1500;
  const KINDS: { id: McpKind; label: MessageKey }[] = [
    { id: "stdio", label: "mcp.kind.stdio" },
    { id: "http", label: "mcp.kind.http" },
    { id: "sse", label: "mcp.kind.sse" },
  ];
  const MODES: { id: Exclude<SlotMode, "saved">; label: MessageKey }[] = [
    { id: "plain", label: "mcp.mode.plain" },
    { id: "secret", label: "mcp.mode.secret" },
    { id: "one_password", label: "mcp.mode.onePassword" },
    { id: "keychain", label: "mcp.mode.keychain" },
  ];

  let list = $state<McpServerList | null>(null);
  let loadError = $state<string | null>(null);
  let keyStore = $state<boolean | null>(null);
  let draft = $state<McpDraft | null>(null);
  let saving = $state(false);
  let formError = $state<string | null>(null);
  let importOpen = $state(false);
  let importText = $state("");
  let importError = $state<string | null>(null);
  let importResult = $state<{ added: string[]; skipped: { name: string; reason: string }[] } | null>(null);
  let importing = $state(false);
  /** What each server is doing right now, so one server's action never relabels another's buttons. */
  type RowAction = "test" | "toggle" | "remove" | "signIn" | "cancelSignIn" | "signOut";
  let pending = $state<Record<string, RowAction>>({});
  let retrying = $state(false);
  let confirmRemove = $state<string | null>(null);
  let rowErrors = $state<Record<string, string>>({});
  let tests = $state<Record<string, { tools: string[] } | { error: string }>>({});
  let timer: ReturnType<typeof setInterval> | null = null;

  const call = (op: DaemonOp) => daemon.request("daemon_call", { op });

  const servers = $derived(list?.servers ?? []);
  const atLimit = $derived(list !== null && servers.length >= list.maxServers);
  const problem = $derived(draft ? draftProblem(draft) : null);
  const preview = $derived.by((): ImportPreview | string | null => {
    if (!importText.trim()) return null;
    const p = prepareImport(importText);
    return typeof p === "string" ? i18n.t(p === "invalidJson" ? "mcp.import.invalidJson" : "mcp.import.noServers") : p;
  });

  function syncPolling(): void {
    const waiting = servers.some((s) => s.signIn === "waiting");
    if (waiting && timer === null) timer = setInterval(() => void load(), POLL_MS);
    if (!waiting && timer !== null) {
      clearInterval(timer);
      timer = null;
    }
  }

  async function load(): Promise<void> {
    try {
      list = normalizeMcpServers(await call({ op: "mcp_servers_list" }));
      loadError = null;
    } catch (e) {
      loadError = sanitizeConnectorError(e);
    }
    syncPolling();
  }

  async function loadKeyStore(): Promise<void> {
    try {
      keyStore = keyStoreReady(await call({ op: "secret_providers_list" }));
    } catch {
      keyStore = null;
    }
  }

  function replace(next: McpServerView): void {
    if (!list) return;
    const i = list.servers.findIndex((s) => s.name === next.name);
    list.servers = i < 0 ? [...list.servers, next] : list.servers.map((s, j) => (j === i ? next : s));
  }

  function openAdd(): void {
    importOpen = false;
    formError = null;
    draft = emptyDraft();
  }

  function openEdit(v: McpServerView): void {
    importOpen = false;
    formError = null;
    draft = draftFromServer(v);
  }

  function closeEditor(): void {
    draft = null;
    formError = null;
  }

  function rows(d: McpDraft): SlotDraft[] {
    return d.kind === "stdio" ? d.env : d.headers;
  }

  function addRow(): void {
    if (!draft) return;
    if (draft.kind === "stdio") draft.env = [...draft.env, emptySlot()];
    else draft.headers = [...draft.headers, emptySlot()];
  }

  function removeRow(i: number): void {
    if (!draft) return;
    if (draft.kind === "stdio") draft.env = draft.env.filter((_, j) => j !== i);
    else draft.headers = draft.headers.filter((_, j) => j !== i);
  }

  function nameTyped(r: SlotDraft): void {
    if (draft) r.mode = modeForName(r.name, draft.kind !== "stdio", r.mode);
  }

  async function save(): Promise<void> {
    if (!draft || problem) return;
    const d = draft;
    const secrets = typedValues(d);
    const wire = draftToWire(d);
    saving = true;
    formError = null;
    try {
      const raw = await call(d.editing ? { op: "mcp_server_update", server: wire } : { op: "mcp_server_add", server: wire });
      const next = normalizeMcpServer(raw);
      if (next) replace(next);
      // Typed values leave the page as soon as they are saved.
      draft = null;
      announcer.announce("workflow", { name: wire.name, status: i18n.t(d.editing ? "mcp.announce.saved" : "mcp.announce.added") });
      await load();
    } catch (e) {
      let message = sanitizeConnectorError(e);
      for (const v of secrets) message = message.split(v).join("[redacted]");
      formError = message;
    } finally {
      saving = false;
    }
  }

  async function act(name: string, kind: RowAction, action: () => Promise<void>): Promise<void> {
    if (pending[name]) return;
    pending = { ...pending, [name]: kind };
    rowErrors = { ...rowErrors, [name]: "" };
    try {
      await action();
    } catch (e) {
      rowErrors = { ...rowErrors, [name]: sanitizeConnectorError(e) };
    } finally {
      const { [name]: _done, ...rest } = pending;
      pending = rest;
    }
  }

  async function retryLoad(): Promise<void> {
    retrying = true;
    try {
      await load();
      if (loadError === null) void loadKeyStore();
    } finally {
      retrying = false;
    }
  }

  const setEnabled = (v: McpServerView, enabled: boolean) =>
    act(v.name, "toggle", async () => {
      const next = normalizeMcpServer(await call({ op: "mcp_server_set_enabled", name: v.name, enabled }));
      if (next) replace(next);
    });

  const remove = (v: McpServerView) =>
    act(v.name, "remove", async () => {
      confirmRemove = null;
      await call({ op: "mcp_server_remove", name: v.name });
      if (list) list.servers = list.servers.filter((s) => s.name !== v.name);
      const { [v.name]: _gone, ...rest } = tests;
      tests = rest;
      announcer.announce("workflow", { name: v.name, status: i18n.t("mcp.announce.removed") });
    });

  const test = (v: McpServerView) =>
    act(v.name, "test", async () => {
      try {
        tests = { ...tests, [v.name]: { tools: normalizeTools(await call({ op: "mcp_server_test", name: v.name })) } };
      } catch (e) {
        tests = { ...tests, [v.name]: { error: sanitizeConnectorError(e) } };
      }
      await load();
    });

  const signIn = (v: McpServerView) =>
    act(v.name, "signIn", async () => {
      const raw = await call({ op: "mcp_server_oauth_start", name: v.name });
      const url = mcpAuthorizeUrl(raw);
      await load();
      if (!url) {
        await call({ op: "mcp_server_oauth_cancel", name: v.name });
        throw new Error(i18n.t("mcp.oauth.notSecure"));
      }
      await openExternal(url);
    });

  const cancelSignIn = (v: McpServerView) =>
    act(v.name, "cancelSignIn", async () => {
      await call({ op: "mcp_server_oauth_cancel", name: v.name });
      await load();
    });

  const signOut = (v: McpServerView) =>
    act(v.name, "signOut", async () => {
      await call({ op: "mcp_server_oauth_disconnect", name: v.name });
      await load();
    });

  async function runImport(): Promise<void> {
    const p = preview;
    if (!p || typeof p === "string") return;
    importing = true;
    importError = null;
    try {
      importResult = normalizeImportResult(await call({ op: "mcp_servers_import", json: p.json }));
      // The pasted text may hold keys: it leaves the page once sent.
      importText = "";
      await load();
    } catch (e) {
      importError = sanitizeConnectorError(e);
    } finally {
      importing = false;
    }
  }

  function closeImport(): void {
    importOpen = false;
    importText = "";
    importError = null;
    importResult = null;
  }

  function where(slot: McpSlotView): string {
    if (slot.savedByTamma || slot.provider === null) return i18n.t("mcp.where.saved");
    if (slot.provider === "one_password") return i18n.t("mcp.where.onePassword", { reference: slot.reference ?? "" });
    return i18n.t("mcp.where.keychain", { reference: slot.reference ?? "" });
  }

  function savedWhere(r: SlotDraft): string {
    if (r.savedWhere === "one_password") return i18n.t("mcp.where.onePassword", { reference: r.reference });
    if (r.savedWhere === "os_keychain" && r.reference) return i18n.t("mcp.where.keychain", { reference: r.reference });
    return i18n.t("mcp.where.saved");
  }

  function summary(v: McpServerView): string {
    return v.kind === "stdio" ? [v.command ?? "", ...v.args].join(" ").trim() : (v.url ?? "");
  }

  function status(v: McpServerView): { text: string; cls: string; icon: "checkCircle" | "alert" | "circleDashed" | "power" } {
    if (!v.enabled) return { text: i18n.t("mcp.status.off"), cls: "text-muted", icon: "power" };
    if (v.lastError) return { text: i18n.t("mcp.status.error"), cls: "text-danger", icon: "alert" };
    if (v.connected) {
      return {
        text: v.toolCount === null ? i18n.t("mcp.status.connected") : i18n.t("mcp.status.tools", { count: v.toolCount }),
        cls: "text-ok",
        icon: "checkCircle",
      };
    }
    return { text: i18n.t("mcp.status.idle"), cls: "text-muted", icon: "circleDashed" };
  }

  $effect(() => {
    if (daemon.connection.phase === "connected" && list === null && loadError === null) {
      void load();
      void loadKeyStore();
    }
  });
  onDestroy(() => {
    if (timer !== null) clearInterval(timer);
  });
</script>

<div class="mx-auto flex max-w-5xl flex-col gap-3 px-6 pb-6" data-testid="mcp-servers">
  <div class="rounded-card bg-surface-2 px-4 py-3 text-xs leading-relaxed text-muted" data-testid="mcp-intro">
    {i18n.t("mcp.intro")}
  </div>

  <div class="flex flex-wrap items-center gap-2">
    <h2 class="text-sm font-semibold" id="mcp-servers-title">{i18n.t("mcp.title")}</h2>
    {#if list}<span class="text-2xs tabular-nums text-faint" data-testid="mcp-count">{i18n.t("mcp.count", { count: servers.length, max: list.maxServers })}</span>{/if}
    <div class="ms-auto flex flex-wrap items-center gap-2">
      <button type="button" class="btn btn-sm" disabled={list === null || atLimit || importOpen} onclick={() => { closeEditor(); importOpen = true; }} data-testid="mcp-import-open">
        <Icon name="upload" size={13} />{i18n.t("mcp.import.open")}
      </button>
      <!-- One primary button on the page: this one, until a form with its own opens. -->
      <button type="button" class="btn btn-sm {draft || importOpen ? '' : 'btn-primary'}" disabled={list === null || atLimit || (draft !== null && draft.editing === null)} onclick={openAdd} data-testid="mcp-add">
        <Icon name="plus" size={13} />{i18n.t("mcp.add")}
      </button>
    </div>
  </div>

  {#if keyStore === false}<p class="text-xs text-warn" role="note" data-testid="mcp-no-key-store">{NO_KEY_STORE_NOTE}</p>{/if}
  {#if loadError}
    <div class="flex flex-wrap items-center gap-2">
      <p class="text-xs text-warn" role="alert" data-testid="mcp-load-error">{i18n.t("connectors.loadError", { reason: loadError })}</p>
      <button type="button" class="btn btn-sm" disabled={retrying} onclick={() => void retryLoad()} data-testid="mcp-retry"><Icon name="refresh" size={12} />{i18n.t("mcp.retry")}</button>
    </div>
  {/if}
  {#if atLimit}<p class="text-xs text-muted" role="note">{i18n.t("mcp.limit", { max: list?.maxServers ?? 32 })}</p>{/if}

  {#if draft}
    {@const d = draft}
    {@const header = d.kind !== "stdio"}
    <form class="card flex flex-col gap-3 p-4 text-xs" aria-labelledby="mcp-editor-title" data-testid="mcp-editor" onsubmit={(e) => { e.preventDefault(); void save(); }}>
      <h3 id="mcp-editor-title" class="text-sm font-semibold">{d.editing ? i18n.t("mcp.editTitle", { name: d.editing }) : i18n.t("mcp.addTitle")}</h3>
      <div class="grid gap-3 sm:grid-cols-[minmax(0,1fr)_auto]">
        <label class="flex min-w-0 flex-col gap-1">
          <span class="font-medium text-fg">{i18n.t("mcp.field.name")}</span>
          <input {...plainText} class="field font-mono" bind:value={d.name} disabled={d.editing !== null} placeholder="notes" data-testid="mcp-name" />
          <span class="text-2xs text-faint">{i18n.t("mcp.field.nameHint")}</span>
        </label>
        <div class="flex flex-col gap-1">
          <span class="font-medium text-fg" id="mcp-kind-label">{i18n.t("mcp.field.kind")}</span>
          <div class="seg self-start" role="radiogroup" aria-labelledby="mcp-kind-label">
            {#each KINDS as k (k.id)}
              <button type="button" role="radio" aria-checked={d.kind === k.id} onclick={() => (d.kind = k.id)} data-testid="mcp-kind-{k.id}">{i18n.t(k.label)}</button>
            {/each}
          </div>
        </div>
      </div>

      {#if d.kind === "stdio"}
        <label class="flex flex-col gap-1">
          <span class="font-medium text-fg">{i18n.t("mcp.field.command")}</span>
          <input {...plainText} class="field font-mono" bind:value={d.command} placeholder="npx" data-testid="mcp-command" />
        </label>
        <label class="flex flex-col gap-1">
          <span class="font-medium text-fg">{i18n.t("mcp.field.args")}</span>
          <textarea {...plainText} class="field min-h-[3.5rem] py-1.5 font-mono" rows="3" bind:value={d.args} placeholder={"-y\n@acme/notes-mcp"} data-testid="mcp-args"></textarea>
          <span class="text-2xs text-faint">{i18n.t("mcp.field.argsHint")}</span>
        </label>
      {:else}
        <label class="flex flex-col gap-1">
          <span class="font-medium text-fg">{i18n.t("mcp.field.url")}</span>
          <input {...plainText} class="field font-mono" type="url" bind:value={d.url} placeholder="https://mcp.example.com/mcp" data-testid="mcp-url" />
          <span class="text-2xs text-faint">{i18n.t("mcp.field.urlHint")}</span>
        </label>
        <label class="flex items-start gap-2">
          <input type="checkbox" class="mt-0.5" bind:checked={d.oauth} data-testid="mcp-oauth" />
          <span class="flex flex-col gap-0.5">
            <span class="font-medium text-fg">{i18n.t("mcp.field.oauth")}</span>
            <span class="text-2xs text-faint">{i18n.t("mcp.field.oauthHint")}</span>
          </span>
        </label>
      {/if}

      <fieldset class="flex flex-col gap-2" data-testid="mcp-rows">
        <legend class="mb-1 font-medium text-fg">{i18n.t(header ? "mcp.field.headers" : "mcp.field.env")}</legend>
        {#each rows(d) as r, i (i)}
          <div class="flex flex-wrap items-center gap-2" data-testid="mcp-row-{i}">
            <input {...plainText} class="field !w-48 font-mono" aria-label={i18n.t("mcp.row.name")} placeholder={header ? "X-Api-Key" : "API_TOKEN"} bind:value={r.name} disabled={r.mode === "saved"} oninput={() => nameTyped(r)} data-testid="mcp-row-name-{i}" />
            {#if r.mode === "saved"}
              <span class="flex min-w-0 flex-1 items-center gap-1.5 text-muted" data-testid="mcp-row-saved-{i}">
                <Icon name="lock" size={12} class="shrink-0" /><span class="truncate">{savedWhere(r)}</span>
              </span>
              <button type="button" class="btn btn-sm btn-ghost" onclick={() => { r.mode = "secret"; r.value = ""; }} data-testid="mcp-row-replace-{i}">{i18n.t("mcp.row.replace")}</button>
            {:else}
              <select class="field !w-40" aria-label={i18n.t("mcp.row.mode")} bind:value={r.mode} data-testid="mcp-row-mode-{i}">
                {#each MODES as m (m.id)}
                  <option value={m.id}>{i18n.t(m.label)}</option>
                {/each}
              </select>
              {#if r.mode === "one_password" || r.mode === "keychain"}
                <input {...plainText} class="field min-w-[12rem] flex-1 font-mono" aria-label={i18n.t("mcp.row.reference")} placeholder={r.mode === "one_password" ? "op://Vault/Item/field" : "service/account"} bind:value={r.reference} data-testid="mcp-row-reference-{i}" />
              {:else}
                <input {...plainText} class="field min-w-[12rem] flex-1 font-mono" type={r.mode === "secret" ? "password" : "text"} autocomplete="off" aria-label={i18n.t("mcp.row.value")} bind:value={r.value} data-testid="mcp-row-value-{i}" />
              {/if}
            {/if}
            <button type="button" class="icon-btn" aria-label={i18n.t("mcp.row.remove", { name: r.name || "—" })} onclick={() => removeRow(i)} data-testid="mcp-row-remove-{i}"><Icon name="x" size={13} /></button>
          </div>
        {/each}
        <button type="button" class="btn btn-sm btn-ghost self-start" onclick={addRow} data-testid="mcp-row-add"><Icon name="plus" size={13} />{i18n.t(header ? "mcp.row.addHeader" : "mcp.row.addEnv")}</button>
        <p class="text-2xs leading-relaxed text-faint">{i18n.t("mcp.row.secretHint")}</p>
      </fieldset>

      <label class="flex items-center gap-2">
        <input type="checkbox" bind:checked={d.enabled} data-testid="mcp-enabled" />
        <span class="font-medium text-fg">{i18n.t("mcp.field.enabled")}</span>
      </label>

      {#if problem && (d.editing || d.name.trim() !== "")}<p class="text-2xs text-warn" role="status" data-testid="mcp-problem">{i18n.t(problem.key, problem.values ?? {})}</p>{/if}
      {#if formError}<p class="text-2xs text-danger" role="alert" data-testid="mcp-form-error">{formError}</p>{/if}
      <div class="flex flex-wrap items-center gap-2">
        <button type="submit" class="btn btn-sm btn-primary" disabled={saving || problem !== null} data-testid="mcp-save">{saving ? i18n.t("mcp.saving") : i18n.t(d.editing ? "mcp.save" : "mcp.addSubmit")}</button>
        <button type="button" class="btn btn-sm btn-ghost" disabled={saving} onclick={closeEditor} data-testid="mcp-cancel">{i18n.t("common.cancel")}</button>
      </div>
    </form>
  {/if}

  {#if importOpen}
    <section class="card flex flex-col gap-3 p-4 text-xs" aria-labelledby="mcp-import-title" data-testid="mcp-import">
      <h3 id="mcp-import-title" class="text-sm font-semibold">{i18n.t("mcp.import.title")}</h3>
      <p class="leading-relaxed text-muted">{i18n.t("mcp.import.body")}</p>
      <textarea {...plainText} class="field min-h-[8rem] py-1.5 font-mono" rows="8" aria-label={i18n.t("mcp.import.label")} placeholder={'{"mcpServers": {"notes": {"command": "npx", "args": ["-y", "@acme/notes-mcp"]}}}'} bind:value={importText} data-testid="mcp-import-text"></textarea>
      {#if typeof preview === "string"}
        <p class="text-2xs text-warn" role="status" data-testid="mcp-import-problem">{preview}</p>
      {:else if preview}
        <ul class="flex flex-col gap-1" data-testid="mcp-import-preview">
          {#each preview.servers as p (p.name)}
            <li class="flex flex-wrap items-center gap-x-2 gap-y-1 rounded-md bg-surface-2 px-2.5 py-1.5" data-testid="mcp-import-server-{p.name}">
              <span class="font-mono font-medium text-fg">{p.name}</span>
              {#if p.kind}<span class="chip !h-5 text-2xs">{i18n.t(`mcp.kind.${p.kind}`)}</span>{/if}
              {#if p.problem}
                <span class="text-warn">{i18n.t(p.problem === "notObject" ? "mcp.import.notObject" : "mcp.import.noCommandOrUrl")}</span>
              {/if}
              {#if p.secrets.length > 0}
                <span class="flex items-center gap-1 text-muted" data-testid="mcp-import-secrets-{p.name}"><Icon name="lock" size={11} />{i18n.t("mcp.import.secrets", { names: p.secrets.join(", ") })}</span>
              {/if}
              {#if p.references.length > 0}
                <span class="flex items-center gap-1 text-muted" data-testid="mcp-import-refs-{p.name}"><Icon name="key" size={11} />{i18n.t("mcp.import.references", { names: p.references.join(", ") })}</span>
              {/if}
            </li>
          {/each}
        </ul>
      {/if}
      {#if importError}<p class="text-2xs text-danger" role="alert">{importError}</p>{/if}
      {#if importResult}
        <div class="flex flex-col gap-1" role="status" data-testid="mcp-import-result">
          <p class="text-ok">{i18n.t("mcp.import.added", { count: importResult.added.length })}</p>
          {#each importResult.skipped as sk, i (`${sk.name}:${i}`)}
            <p class="text-warn" data-testid="mcp-import-skipped-{sk.name}">{i18n.t("mcp.import.skipped", { name: sk.name, reason: sk.reason })}</p>
          {/each}
        </div>
      {/if}
      <div class="flex flex-wrap items-center gap-2">
        <button type="button" class="btn btn-sm btn-primary" disabled={importing || !preview || typeof preview === "string"} onclick={() => void runImport()} data-testid="mcp-import-submit">{importing ? i18n.t("mcp.import.importing") : i18n.t("mcp.import.submit")}</button>
        <button type="button" class="btn btn-sm btn-ghost" disabled={importing} onclick={closeImport} data-testid="mcp-import-close">{i18n.t(importResult ? "common.close" : "common.cancel")}</button>
      </div>
    </section>
  {/if}

  {#if list === null && !loadError}
    <p class="text-xs text-muted" role="status">{i18n.t("connectors.loading")}</p>
  {:else if list}
    <ul class="flex flex-col gap-2" aria-labelledby="mcp-servers-title" data-testid="mcp-list">
      {#each servers as v (v.name)}
        {@const st = status(v)}
        {@const t = tests[v.name]}
        {@const secrets = [...v.env, ...v.headers].filter((x) => x.secret)}
        <li class="card flex flex-col gap-2 p-3 text-xs" data-testid="mcp-server-{v.name}" data-enabled={v.enabled}>
          <div class="flex flex-wrap items-center gap-2">
            <Icon name={v.kind === "stdio" ? "terminal" : "globe"} size={14} class="text-muted" />
            <span class="font-medium text-fg">{v.name}</span>
            <span class="chip !h-5 text-2xs">{i18n.t(`mcp.kind.${v.kind}`)}</span>
            <span class="chip !h-5 text-2xs {v.enabled ? 'text-ok' : 'text-muted'}" data-testid="mcp-badge-{v.name}">{i18n.t(v.enabled ? "mcp.badge.on" : "mcp.badge.off")}</span>
            <span class="ms-auto flex items-center gap-1 {st.cls}" data-testid="mcp-status-{v.name}"><Icon name={st.icon} size={13} />{st.text}</span>
          </div>
          <p class="truncate font-mono text-2xs text-muted" title={summary(v)}>{summary(v)}</p>
          {#if secrets.length > 0}
            <div class="flex flex-wrap gap-1.5">
              {#each secrets as x (x.name)}
                <span class="flex min-w-0 max-w-full items-center gap-1 rounded-md bg-surface-2 px-2 py-0.5 text-2xs text-muted" data-testid="mcp-secret-{v.name}-{x.name}">
                  <Icon name="lock" size={11} class="shrink-0" /><span class="font-mono text-fg">{x.name}</span><span class="truncate">· {where(x)}</span>
                </span>
              {/each}
            </div>
          {/if}
          {#if v.lastError && v.enabled}<p class="text-2xs text-danger" data-testid="mcp-error-{v.name}">{v.lastError}</p>{/if}
          {#if t}
            {#if "error" in t}
              <p class="text-2xs text-danger" role="alert" data-testid="mcp-test-{v.name}">{i18n.t("mcp.test.failed", { reason: t.error })}</p>
            {:else}
              <p class="text-2xs text-ok" role="status" data-testid="mcp-test-{v.name}">{i18n.t("mcp.test.ok", { count: t.tools.length, tools: t.tools.slice(0, 8).join(", ") })}</p>
            {/if}
          {/if}
          {#if v.oauth}
            <div class="flex flex-wrap items-center gap-2 text-2xs" data-testid="mcp-oauth-{v.name}">
              {#if v.signIn === "waiting"}
                <span class="text-muted" role="status">{i18n.t("mcp.oauth.waiting")}</span>
                <button type="button" class="btn btn-sm btn-ghost" disabled={pending[v.name] !== undefined} onclick={() => void cancelSignIn(v)} data-testid="mcp-oauth-cancel-{v.name}">{i18n.t("common.cancel")}</button>
              {:else if v.signedIn}
                <span class="chip !h-5 text-ok">{i18n.t("mcp.oauth.signedIn")}</span>
                <button type="button" class="btn btn-sm btn-ghost text-muted hover:text-danger" disabled={pending[v.name] !== undefined} onclick={() => void signOut(v)} data-testid="mcp-oauth-out-{v.name}">{i18n.t("mcp.oauth.signOut")}</button>
              {:else}
                <span class="text-muted">{i18n.t("mcp.oauth.needed")}</span>
                <button type="button" class="btn btn-sm" disabled={pending[v.name] !== undefined} onclick={() => void signIn(v)} data-testid="mcp-oauth-in-{v.name}">{i18n.t("mcp.oauth.signIn")}</button>
              {/if}
              {#if v.signIn === "failed" && v.signInError !== "cancelled"}<span class="text-danger">{i18n.t("mcp.oauth.failed")}</span>{/if}
            </div>
          {/if}
          {#if rowErrors[v.name]}<p class="text-2xs text-danger" role="alert">{rowErrors[v.name]}</p>{/if}
          <div class="flex flex-wrap items-center gap-2 pt-0.5">
            <button type="button" class="btn btn-sm" disabled={pending[v.name] !== undefined || !v.enabled} onclick={() => void test(v)} data-testid="mcp-test-btn-{v.name}">
              <Icon name="refresh" size={12} />{pending[v.name] === "test" ? i18n.t("mcp.test.running") : i18n.t("mcp.test.run")}
            </button>
            <button type="button" class="btn btn-sm btn-ghost" disabled={pending[v.name] !== undefined} onclick={() => openEdit(v)} data-testid="mcp-edit-{v.name}">{i18n.t("mcp.edit")}</button>
            <button type="button" class="btn btn-sm btn-ghost" disabled={pending[v.name] !== undefined} onclick={() => void setEnabled(v, !v.enabled)} data-testid="mcp-toggle-{v.name}">{i18n.t(v.enabled ? "mcp.turnOff" : "mcp.turnOn")}</button>
            {#if confirmRemove === v.name}
              <button type="button" class="btn btn-sm border-danger/50 text-danger" disabled={pending[v.name] !== undefined} onclick={() => void remove(v)} data-testid="mcp-remove-confirm-{v.name}">{i18n.t("mcp.removeConfirm")}</button>
              <button type="button" class="btn btn-sm btn-ghost" onclick={() => (confirmRemove = null)} data-testid="mcp-remove-cancel-{v.name}">{i18n.t("common.cancel")}</button>
            {:else}
              <button type="button" class="btn btn-sm btn-ghost text-muted hover:text-danger" disabled={pending[v.name] !== undefined} onclick={() => (confirmRemove = v.name)} data-testid="mcp-remove-{v.name}">{i18n.t("mcp.remove")}</button>
            {/if}
          </div>
        </li>
      {:else}
        <li class="card flex items-center gap-3 px-4 py-3 text-xs text-muted" data-testid="mcp-empty">
          <Icon name="server" size={16} class="shrink-0 text-faint" />
          <span>{i18n.t("mcp.empty")}</span>
        </li>
      {/each}
    </ul>
  {/if}
</div>
