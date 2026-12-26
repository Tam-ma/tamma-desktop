<!--
  CLI subscription authentication row inside ProviderInstanceCard and the
  AddProviderInstanceDialog wizard (modeled on T3 Code's ProviderAuthenticationSection).
  Launches each CLI's own login command inside ProviderAuthTerminal. API keys for an agent are
  set in the account's Environment section instead.
-->
<script lang="ts">
  import { usage } from "../../../stores/usage.svelte";
  import { daemon } from "../../../stores/daemon.svelte";
  import { t } from "../../../i18n/i18n.svelte";
  import Icon from "../../primitives/Icon.svelte";
  import ProviderAuthTerminal from "./ProviderAuthTerminal.svelte";
  import AgyUpdates from "./AgyUpdates.svelte";
  import { getDriverMeta } from "./providerDriverMeta";
  import { cannotRunReason, SIGN_IN_AGAIN, signInBlocked, type ProviderDetection, type ProviderInstance } from "./providerStatus";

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
  let openedAutomatically = $state(false);
  let busy = $state<"check" | "signout" | null>(null);
  let error = $state<string | null>(null);

  const folder = $derived(instance.accountFolder ?? (typeof instance.accountHome === "object" ? instance.accountHome.custom : null));
  const meta = $derived(getDriverMeta(instance.driver));
  const driverLabel = $derived(meta?.label ?? instance.displayName);
  const loginCmd = $derived(
    detection?.loginCommand?.join(" ") ?? meta?.loginCommandDisplay ?? driverLabel,
  );
  const installed = $derived(detection?.installed ?? false);
  const signedIn = $derived(detection?.authState === "authenticated");
  // Signing in here would replace someone else's sign-in: no sign-in at all, only the reason.
  // An account that must sign in again (its own sign-in couldn't be confirmed) still can.
  const cannotRun = $derived(signInBlocked(detection?.authState, detection?.authReason));
  const signInAgain = $derived(!signedIn && detection?.authReason === SIGN_IN_AGAIN);

  $effect(() => {
    if (cannotRun) terminalOpen = false;
  });

  $effect(() => {
    if (!openedAutomatically && autoOpenTerminal && installed && !signedIn && !cannotRun && !daemonOffline) {
      openedAutomatically = true;
      terminalOpen = true;
    }
  });

  $effect(() => {
    if (!terminalOpen || daemonOffline || signedIn || cannotRun || error) return;
    let pending = false;
    const timer = setInterval(async () => {
      if (pending) return;
      pending = true;
      try {
        await onRefreshDetection();
        if (detection?.authState === "authenticated") {
          terminalOpen = false;
          void usage.checkAccount(instance.instanceId);
        }
      } catch {
        /* Keep the last explicit sign-in result visible. */
      } finally {
        pending = false;
      }
    }, 4000);
    return () => clearInterval(timer);
  });

  async function recheck(verify = false): Promise<void> {
    busy = "check";
    error = null;
    try {
      if (verify && installed && instance.driver.startsWith("acpRegistry:")) {
        await daemon.request("daemon_call", { op: { op: "provider_acp_verify", instance_id: instance.instanceId } });
      }
      await onRefreshDetection();
      if (detection?.authState === "authenticated") {
        terminalOpen = false;
        void usage.checkAccount(instance.instanceId, true);
      }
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

</script>

<div class="flex flex-col gap-3" data-testid="provider-auth-section">
  <div class="flex flex-wrap items-start justify-between gap-3">
    <div class="min-w-0 flex-1">
      <p class="text-xs font-medium text-fg">{#if folder}
        {instance.accountFolderSource && instance.accountHome === "system"
          ? t("provider.folderSummaryFrom", {folder, source: instance.accountFolderSource})
          : t("provider.folderSummary", {folder})}
      {:else if instance.accountHome === "isolated"}
        Separate account
      {:else}
        Uses your normal {driverLabel} sign-in
      {/if}</p>
      <p class="mt-0.5 text-xs text-muted">
        {#if !detection}
          Checking {driverLabel} installation and sign-in status…
        {:else if !installed}
          Install <code class="font-mono text-fg">{detection.binaryName}</code> on your machine or set a custom binary path below, then sign in with the CLI.
        {:else if cannotRun}
          <span class="font-medium text-warn" data-testid="provider-cannot-run">{t("provider.cannotRun")}</span> · {cannotRunReason(detection.authReason)}
        {:else if signInAgain}
          <span class="font-medium text-warn" data-testid="provider-sign-in-again">{cannotRunReason(detection.authReason)}</span>
        {:else if signedIn}
          {#if detection.authEmail}
            Signed in as <span class="font-medium text-fg">{detection.authEmail}</span>
            {#if detection.authMethod} · {detection.authMethod}{/if}.
          {:else}
            Signed in via {driverLabel} CLI{detection.authMethod ? ` (${detection.authMethod})` : ""}.
          {/if}
        {:else if detection.loginFlow === "code"}
          <span data-testid="provider-code-sign-in">{t("provider.codeSignIn.hint")}</span>
        {:else if detection.usesApiKey}
          <span data-testid="provider-uses-api-key">{t("provider.usesApiKeyDetail")}</span>
          To use your subscription instead, run <code class="font-mono text-fg">{loginCmd}</code> in the terminal.
        {:else if detection.authState === "required"}
          Not signed in. Run <code class="font-mono text-fg">{loginCmd}</code> in the terminal to sign in with your own subscription.
        {:else}
          Sign in with <code class="font-mono text-fg">{loginCmd}</code> in the terminal if this CLI requires login.
        {/if}
      </p>
    </div>

    <div class="flex flex-wrap items-center gap-1.5">
      {#if !terminalOpen && !cannotRun}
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
          <Icon name="terminal" size={12} />{signedIn ? "Change account" : "Sign in"}
        </button>
      {/if}
      <button
        type="button"
        class="btn btn-sm btn-ghost"
        disabled={busy !== null}
        data-testid="provider-recheck-btn"
        onclick={() => void recheck(true)}
      >
        <Icon name="refresh" size={12} />{busy === "check" ? "Checking…" : "Check status"}
      </button>
      {#if signedIn && !terminalOpen && instance.accountHome === "isolated"}
        <button
          type="button"
          class="btn btn-sm btn-ghost text-muted"
          disabled={daemonOffline || busy !== null}
          data-testid="provider-signout-btn"
          onclick={() => void signOut()}
        >
          {busy === "signout" ? "Signing out…" : "Sign out"}
        </button>
      {/if}
    </div>
  </div>

  {#if instance.driver === "antigravity" && installed}
    <AgyUpdates instanceId={instance.instanceId} {daemonOffline} onUpdated={onRefreshDetection} />
  {/if}

  {#if terminalOpen}
    <ProviderAuthTerminal
      instanceId={instance.instanceId}
      {driverLabel}
      loginCommandDisplay={loginCmd}
      onExit={(code) => void recheck(code === 0)}
      onCancel={() => (terminalOpen = false)}
    />
  {/if}

  {#if error}
    <p class="text-xs text-danger" role="alert">{error}</p>
  {/if}
</div>
