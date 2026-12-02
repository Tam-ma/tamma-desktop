<!--
  Wave 13D guided Account Connection: an explicit setup check
  (`provider.account.setup.check`), the provider's official sign-in run by
  tammad inside the account's private profile (`provider.account.login.*`,
  polled while pending) and an explicit model refresh. Nothing here runs in
  the background, and no credential is ever typed into or sent from the
  WebView: the device page and one-time code are the only things shown.
-->
<script lang="ts">
  import { onDestroy, onMount } from "svelte";
  import { i18n } from "../../i18n/i18n.svelte";
  import { normalizeLogin, normalizeSetup, type LoginView, type SetupReport } from "../../usage/provider-setup";
  import { daemon } from "../../stores/daemon.svelte";
  import Icon from "../primitives/Icon.svelte";
  import { cannotRunReason } from "../settings/providers/providerStatus";

  let { instanceId, pollMs = 1_500, initialLogin = false, onClose }: { instanceId: string; pollMs?: number; initialLogin?: boolean; onClose?: (() => void) | undefined } = $props();

  let report = $state<SetupReport | null>(null);
  let login = $state<LoginView | null>(null);
  let models = $state<number | null>(null);
  let busy = $state<"check" | "login" | "models" | null>(null);
  let error = $state<string | null>(null);
  let timer: ReturnType<typeof setTimeout> | null = null;

  const message = (e: unknown) => (e instanceof Error ? e.message : String(e));

  function stopPolling(): void {
    if (timer !== null) clearTimeout(timer);
    timer = null;
  }
  onDestroy(stopPolling);
  onMount(() => { if (initialLogin) void signIn(); });

  async function check(): Promise<void> {
    busy = "check";
    error = null;
    try {
      report = normalizeSetup(await daemon.request("daemon_call", { op: { op: "provider_setup_check", instance_id: instanceId } }));
      if (report.pendingLogin) track(report.pendingLogin);
    } catch (e) {
      error = message(e);
    } finally {
      busy = null;
    }
  }

  function track(view: LoginView | null): void {
    login = view;
    stopPolling();
    if (view?.status === "pending") timer = setTimeout(() => void poll(view.loginId), pollMs);
  }

  async function poll(loginId: string): Promise<void> {
    try {
      const raw = await daemon.request("daemon_call", { op: { op: "provider_login_status", login_id: loginId } });
      const view = normalizeLogin((raw as Record<string, unknown>)["login"]);
      track(view);
      if (view && view.status !== "pending") await check();
    } catch (e) {
      error = message(e);
      stopPolling();
    }
  }

  async function signIn(): Promise<void> {
    busy = "login";
    error = null;
    try {
      const raw = await daemon.request("daemon_call", { op: { op: "provider_login_start", instance_id: instanceId } });
      track(normalizeLogin((raw as Record<string, unknown>)["login"]));
    } catch (e) {
      error = message(e);
    } finally {
      busy = null;
    }
  }

  async function closeLogin(): Promise<void> {
    if (login?.status === "pending") {
      try {
        await daemon.request("daemon_call", { op: { op: "provider_login_cancel", login_id: login.loginId } });
      } catch (e) {
        error = message(e);
        return;
      }
    }
    stopPolling();
    onClose?.();
  }

  async function refreshModels(): Promise<void> {
    busy = "models";
    error = null;
    try {
      const raw = (await daemon.request("daemon_call", { op: { op: "provider_models_refresh", instance_id: instanceId } })) as Record<string, unknown>;
      models = Array.isArray(raw["models"]) ? raw["models"].length : 0;
    } catch (e) {
      error = message(e);
    } finally {
      busy = null;
    }
  }

  const authKey = $derived(report ? (`providerSetup.auth.${report.auth.state}` as const) : null);
  // An account that can't run is never signed in here: it would replace someone else's sign-in.
  const cannotRun = $derived(report?.auth.state === "cannot_run");
  const canSignIn = $derived(report !== null && !cannotRun && (report.auth.state === "required" || report.loginMethod === "acp_authenticate") && login?.status !== "pending");
</script>

<section class="flex flex-col gap-2" data-testid="provider-setup" aria-labelledby="provider-setup-title">
  <div class="flex items-center gap-2">
    {#if onClose}
      <button type="button" class="btn btn-sm" disabled={busy === "login"} onclick={() => void closeLogin()}>
        {i18n.t(login?.status === "pending" ? "common.cancel" : "common.close")}
      </button>
    {/if}
    <h4 id="provider-setup-title" class="eyebrow flex-1">{i18n.t("providerSetup.title")}</h4>
    <button type="button" class="btn btn-sm" disabled={busy !== null} onclick={() => void check()}>
      {busy === "check" ? i18n.t("providerSetup.checking") : i18n.t("providerSetup.check")}
    </button>
  </div>

  {#if report}
    <p class="flex items-center gap-1.5" data-testid="setup-ready" data-ready={report.ready || undefined}>
      <Icon name={report.ready ? "check" : "alert"} size={13} class={report.ready ? "text-accent" : "text-warn"} />
      <span class="font-medium">{report.ready ? i18n.t("providerSetup.ready") : i18n.t("providerSetup.notReady")}</span>
      {#if authKey}<span class="text-faint">· {i18n.t(authKey)}</span>{/if}
    </p>
    <ol class="flex flex-col gap-1">
      {#each report.steps as step (step.id)}
        <li class="flex items-start gap-2 rounded-md bg-surface-2 px-2 py-1.5" data-done={step.done || undefined}>
          <Icon name={step.done ? "check" : "circleDashed"} size={13} class="mt-0.5 shrink-0 {step.done ? 'text-accent' : 'text-faint'}" />
          <span class="min-w-0 flex-1">
            {#if step.id === "cannot_run"}
              <span class="block text-warn" data-testid="setup-cannot-run">{i18n.t("provider.cannotRun")}</span>
              <span class="block text-2xs text-faint">{cannotRunReason(report.auth.code)}</span>
            {:else}
              <span class="block">{step.title}</span>
              {#if step.detail}<span class="block text-2xs text-faint">{step.detail}</span>{/if}
            {/if}
          </span>
        </li>
      {/each}
    </ol>
    <div class="flex flex-wrap gap-2">
      {#if canSignIn}
        <button type="button" class="btn btn-sm btn-primary" disabled={busy !== null} onclick={() => void signIn()}>{i18n.t("providerSetup.signIn")}</button>
      {/if}
      <button type="button" class="btn btn-sm" disabled={busy !== null} onclick={() => void refreshModels()}>{i18n.t("providerSetup.models")}</button>
    </div>
    {#if canSignIn}<p class="text-2xs text-faint">{i18n.t("providerSetup.signInNote")}</p>{/if}
  {/if}

  {#if login}
    <div class="rounded-md border border-line px-2 py-1.5" role="status" data-testid="login-status" data-status={login.status}>
      {#if login.status === "pending"}
        <p class="font-medium">{i18n.t("providerSetup.signingIn")}</p>
        {#if login.verificationUri}
          <p>
            {i18n.t("providerSetup.verifyAt", { uri: "" })}<a class="text-accent underline" href={login.verificationUri} target="_blank" rel="noopener noreferrer">{login.verificationUri}</a>
          </p>
        {/if}
        {#if login.userCode}<p class="font-mono tabular-nums" data-testid="login-code">{i18n.t("providerSetup.userCode", { code: login.userCode })}</p>{/if}
      {:else if login.status === "completed"}
        <p class="text-accent">{i18n.t("providerSetup.login.completed")}</p>
      {:else if login.status === "cancelled"}
        <p class="text-faint">{i18n.t("providerSetup.login.cancelled")}</p>
      {:else}
        <p class="text-danger">{i18n.t("providerSetup.login.failed", { detail: login.detail || "—" })}</p>
      {/if}
    </div>
  {/if}

  {#if models !== null}<p class="text-faint" data-testid="models-count">{i18n.t("providerSetup.modelsCount", { count: models })}</p>{/if}
  {#if error}<p class="text-danger" role="alert">{i18n.t("providerSetup.error", { reason: error })}</p>{/if}
</section>
