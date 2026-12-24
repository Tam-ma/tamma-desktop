<!--
  CLI subscription authentication row inside ProviderInstanceCard and the
  AddProviderInstanceDialog wizard (modeled on T3 Code's ProviderAuthenticationSection).
  Launches each CLI's own login command inside ProviderAuthTerminal — never asks
  for API keys or manages credentials.
-->
<script lang="ts">
  import { i18n } from "../../../i18n/i18n.svelte";
  import { daemon } from "../../../stores/daemon.svelte";
  import Icon from "../../primitives/Icon.svelte";
  import ProviderAuthTerminal from "./ProviderAuthTerminal.svelte";
  import { getDriverMeta } from "./providerDriverMeta";
  import type { ProviderDetection, ProviderInstance } from "./providerStatus";

  let {
    instance,
    detection,
    daemonOffline = false,
    autoOpenTerminal = false,
    onRefreshDetection,
    onSignedOut,
  }: {
    instance: ProviderInstance;
    detection: ProviderDetection | undefined;
    daemonOffline?: boolean;
    autoOpenTerminal?: boolean;
    onRefreshDetection: () => Promise<void>;
    onSignedOut?: (() => Promise<void>) | undefined;
  } = $props();

  let terminalOpen = $state(false);
  let busy = $state<"check" | "signout" | null>(null);
  let error = $state<string | null>(null);

  const meta = $derived(getDriverMeta(instance.driver));
  const driverLabel = $derived(meta?.label ?? instance.driver);
  const loginCmd = $derived(
    detection?.loginCommand?.join(" ") ?? meta?.loginCommandDisplay ?? `${instance.driver} login`,
  );
  const installed = $derived(detection?.installed ?? false);
  const signedIn = $derived(detection?.authState === "authenticated");

  $effect(() => {
    if (autoOpenTerminal && installed && !signedIn && !daemonOffline) {
      terminalOpen = true;
    }
  });

  $effect(() => {
    if (!terminalOpen || daemonOffline || signedIn) return;
    let pending = false;
    const timer = setInterval(async () => {
      if (pending) return;
      pending = true;
      try { await recheck(); } finally { pending = false; }
      if (detection?.authState === "authenticated") terminalOpen = false;
    }, 4000);
    return () => clearInterval(timer);
  });

  async function recheck(): Promise<void> {
    busy = "check";
    error = null;
    try {
      await onRefreshDetection();
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      busy = null;
    }
  }

  async function signOut(): Promise<void> {
    busy = "signout";
    error = null;
    terminalOpen = false;
    try {
      await daemon.request("daemon_call", {
        op: {
          op: "provider_account_signout",
          instance_id: instance.instanceId,
          ...(instance.generation !== null ? { expected_generation: instance.generation } : {}),
        },
      });
      await onSignedOut?.();
      await onRefreshDetection();
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      busy = null;
    }
  }

  async function handleTerminalExit(): Promise<void> {
    await recheck();
    if (detection?.authState === "authenticated") {
      terminalOpen = false;
    }
  }
</script>

<div class="flex flex-col gap-3" data-testid="provider-auth-section">
  <div class="flex flex-wrap items-start justify-between gap-3">
    <div class="min-w-0 flex-1">
      <p class="text-xs font-medium text-fg">{instance.accountHome === "isolated" ? i18n.t("providers.auth.separate") : i18n.t("providers.auth.shared", { provider: driverLabel })}</p>
      <p class="mt-0.5 text-xs text-muted">
        {#if !detection}
          {i18n.t("providers.auth.checking", { provider: driverLabel })}
        {:else if !installed}
          {i18n.t("providers.auth.install")} <code class="font-mono text-fg">{detection.binaryName}</code>
        {:else if signedIn}
          {#if detection.authEmail}
            {i18n.t("providers.auth.signedInAs")} <bdi class="font-medium text-fg">{detection.authEmail}</bdi>
            {#if detection.authMethod} · <bdi>{detection.authMethod}</bdi>{/if}
          {:else if detection.authMethod}
            {i18n.t("providers.auth.signedInMethod", { provider: driverLabel, method: detection.authMethod })}
          {:else}
            {i18n.t("providers.auth.signedIn", { provider: driverLabel })}
          {/if}
        {:else if detection.authState === "required"}
          {i18n.t("providers.auth.required")} <code class="font-mono text-fg">{loginCmd}</code>
        {:else}
          {i18n.t("providers.auth.maybe")} <code class="font-mono text-fg">{loginCmd}</code>
        {/if}
      </p>
    </div>

    <div class="flex flex-wrap items-center gap-1.5">
      {#if !terminalOpen}
        <button
          type="button"
          class="btn btn-sm {signedIn ? '' : 'btn-primary'}"
          disabled={daemonOffline || !installed || busy !== null}
          data-testid="provider-signin-btn"
          onclick={() => {
            error = null;
            terminalOpen = true;
          }}
        >
          <Icon name="terminal" size={12} />{signedIn ? i18n.t("providers.auth.change") : i18n.t("providerSetup.signIn")}
        </button>
      {/if}
      <button
        type="button"
        class="btn btn-sm btn-ghost"
        disabled={busy !== null}
        data-testid="provider-recheck-btn"
        onclick={() => void recheck()}
      >
        <Icon name="refresh" size={12} />{busy === "check" ? i18n.t("common.checking") : i18n.t("providers.auth.check")}
      </button>
      {#if signedIn && !terminalOpen && instance.accountHome === "isolated"}
        <button
          type="button"
          class="btn btn-sm btn-ghost text-muted"
          disabled={daemonOffline || busy !== null}
          data-testid="provider-signout-btn"
          onclick={() => void signOut()}
        >
          {busy === "signout" ? i18n.t("providers.auth.signingOut") : i18n.t("providers.auth.signOut")}
        </button>
      {/if}
    </div>
  </div>

  {#if terminalOpen}
    <ProviderAuthTerminal
      instanceId={instance.instanceId}
      {driverLabel}
      loginCommandDisplay={loginCmd}
      onExit={() => void handleTerminalExit()}
      onCancel={() => (terminalOpen = false)}
    />
  {/if}

  {#if error}
    <p class="text-xs text-danger" role="alert">{error}</p>
  {/if}
</div>
