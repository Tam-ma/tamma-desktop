<!--
  Juice design connector: the person's sign-in, by browser or by API key.
  The designer role makes the design calls through governed tools; this card
  only connects, disconnects and reports. A key typed here goes straight to the
  daemon, which keeps it in the system keychain. It is never shown again.
-->
<script lang="ts">
  import { plainText } from "../../text-entry";
  import { onDestroy } from "svelte";
  import { juiceAuthorizeUrl, normalizeJuiceStatus, type JuiceStatus } from "../../connectors/juice";
  import { sanitizeConnectorError } from "../../connectors/model";
  import { i18n } from "../../i18n/i18n.svelte";
  import type { MessageKey } from "../../i18n/catalog.en";
  import type { DaemonOp } from "../../ipc/daemon-ops";
  import { openExternal } from "../../shell/open-external";
  import { daemon } from "../../stores/daemon.svelte";
  import Icon from "../primitives/Icon.svelte";

  /** How often the card asks whether the browser sign-in has finished. */
  const POLL_MS = 1500;

  const REASONS: Record<string, MessageKey> = {
    unreachable: "connectors.juice.error.unreachable",
    not_supported: "connectors.juice.error.not_supported",
    denied: "connectors.juice.error.denied",
    bad_callback: "connectors.juice.error.bad_callback",
    timed_out: "connectors.juice.error.timed_out",
    cancelled: "connectors.juice.error.cancelled",
    exchange: "connectors.juice.error.exchange",
    store: "connectors.juice.error.store",
    invalid_key: "connectors.juice.error.invalid_key",
    key_refused: "connectors.juice.error.key_refused",
    key_unchecked: "connectors.juice.error.key_unchecked",
  };

  let status = $state<JuiceStatus | null>(null);
  let error = $state<string | null>(null);
  let busy = $state(false);
  let keyOpen = $state(false);
  let key = $state("");
  let confirmSignOut = $state(false);
  let timer: ReturnType<typeof setInterval> | null = null;

  const call = (op: DaemonOp) => daemon.request("daemon_call", { op });

  function stopPolling(): void {
    if (timer !== null) clearInterval(timer);
    timer = null;
  }

  function apply(next: JuiceStatus): void {
    status = next;
    if (next.signIn !== "waiting") stopPolling();
    else if (timer === null) timer = setInterval(() => void refresh(), POLL_MS);
    if (next.connected) {
      keyOpen = false;
      error = null;
    }
  }

  async function refresh(): Promise<void> {
    try {
      apply(normalizeJuiceStatus(await call({ op: "connector_juice_status" })));
    } catch (e) {
      stopPolling();
      error = sanitizeConnectorError(e);
    }
  }

  /** Runs one sign-in action. `secret` is scrubbed from any error before it is shown. */
  async function run(action: () => Promise<void>, secret?: string): Promise<void> {
    busy = true;
    error = null;
    try {
      await action();
    } catch (e) {
      error = sanitizeConnectorError(e, secret);
    } finally {
      busy = false;
    }
  }

  const signIn = () =>
    run(async () => {
      const raw = await call({ op: "connector_juice_sign_in_start" });
      const url = juiceAuthorizeUrl(raw);
      if (!url) {
        apply(normalizeJuiceStatus(await call({ op: "connector_juice_sign_in_cancel" })));
        error = i18n.t("connectors.juice.error.not_supported");
        return;
      }
      apply(normalizeJuiceStatus((raw as Record<string, unknown>)["status"]));
      await openExternal(url);
    });

  const cancel = () => run(async () => apply(normalizeJuiceStatus(await call({ op: "connector_juice_sign_in_cancel" }))));

  function saveKey(): Promise<void> {
    const typed = key;
    // The field is emptied before the call so the key is not left on the page.
    key = "";
    return run(async () => apply(normalizeJuiceStatus(await call({ op: "connector_juice_key_set", key: typed }))), typed);
  }

  const signOut = () =>
    run(async () => {
      confirmSignOut = false;
      apply(normalizeJuiceStatus(await call({ op: "connector_juice_sign_out" })));
    });

  const failure = $derived.by(() => {
    if (error) return error;
    if (status?.signIn !== "failed" || status.signInError === "cancelled") return null;
    const known = status.signInError ? REASONS[status.signInError] : undefined;
    return known ? i18n.t(known) : (status.signInMessage ?? i18n.t("connectors.juice.error.exchange"));
  });

  $effect(() => {
    if (daemon.connection.phase === "connected" && status === null && error === null) void refresh();
  });
  onDestroy(stopPolling);
</script>

<article class="card flex flex-col gap-2.5 p-3 text-xs" data-testid="connector-juice" data-state={status === null ? "loading" : status.connected ? "connected" : status.signIn}>
  <div class="flex flex-wrap items-center gap-2">
    <Icon name="sparkles" size={14} class="text-muted" />
    <span class="font-semibold text-fg">{i18n.t("connectors.kind.juice")}</span>
    {#if status?.connected}
      <span class="chip ms-auto !h-5 text-2xs text-ok" data-testid="juice-connected">
        {i18n.t(status.method === "api_key" ? "connectors.juice.connectedKey" : "connectors.juice.connectedBrowser")}
      </span>
    {/if}
  </div>
  <p class="leading-relaxed text-muted">{i18n.t("connectors.juice.description")}</p>

  <!-- A failed first load is a quiet note: the page already announces what it could not load. -->
  {#if failure}<p class="text-2xs text-danger" role={status === null ? "status" : "alert"} data-testid="juice-error">{failure}</p>{/if}

  {#if status === null}
    {#if !error}<p class="text-muted" role="status">{i18n.t("connectors.loading")}</p>{/if}
  {:else if !status.storeAvailable}
    <p class="text-2xs text-warn" role="alert" data-testid="juice-no-store">{i18n.t("connectors.juice.noStore")}</p>
  {:else if status.connected}
    <div class="flex flex-wrap items-center gap-2">
      {#if confirmSignOut}
        <button type="button" class="btn btn-sm border-danger/50 text-danger" disabled={busy} onclick={() => void signOut()} data-testid="juice-sign-out-confirm">{i18n.t("connectors.juice.confirmSignOut")}</button>
        <button type="button" class="btn btn-sm btn-ghost" disabled={busy} onclick={() => (confirmSignOut = false)} data-testid="juice-sign-out-cancel">{i18n.t("common.cancel")}</button>
      {:else}
        <button type="button" class="btn btn-sm btn-ghost text-muted hover:text-danger" onclick={() => (confirmSignOut = true)} data-testid="juice-sign-out">{i18n.t("connectors.juice.signOut")}</button>
      {/if}
    </div>
  {:else if status.signIn === "waiting"}
    <p class="text-muted" role="status" data-testid="juice-waiting">{i18n.t("connectors.juice.waiting")}</p>
    <button type="button" class="btn btn-sm self-start" disabled={busy} onclick={() => void cancel()} data-testid="juice-cancel">{i18n.t("common.cancel")}</button>
  {:else}
    <div class="flex flex-wrap items-center gap-2">
      <button type="button" class="btn btn-sm" disabled={busy} onclick={() => void signIn()} data-testid="juice-sign-in">{i18n.t("connectors.juice.signIn")}</button>
      {#if !keyOpen}
        <button type="button" class="btn btn-sm btn-ghost" disabled={busy} onclick={() => (keyOpen = true)} data-testid="juice-use-key">{i18n.t("connectors.juice.useKey")}</button>
      {/if}
    </div>
    {#if keyOpen}
      <form class="flex flex-wrap items-center gap-2" onsubmit={(e) => { e.preventDefault(); void saveKey(); }}>
        <input {...plainText}
          class="field !h-7 !w-64 font-mono"
          type="password"
          autocomplete="off"
          aria-label={i18n.t("connectors.juice.keyLabel")}
          placeholder="ms_live_…"
          bind:value={key}
          data-testid="juice-key"
        />
        <button type="submit" class="btn btn-sm btn-primary" disabled={busy || !key.trim()} data-testid="juice-key-save">{i18n.t("connectors.juice.saveKey")}</button>
        <button type="button" class="btn btn-sm btn-ghost" disabled={busy} onclick={() => { key = ""; keyOpen = false; }} data-testid="juice-key-cancel">{i18n.t("common.cancel")}</button>
      </form>
      <p class="text-2xs text-muted">{i18n.t("connectors.juice.keyNote")}</p>
    {/if}
  {/if}
</article>
