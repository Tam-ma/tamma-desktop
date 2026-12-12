<!--
  @component
  **Install** beside "How to install": runs the provider's official install command for this
  computer (action `provider.cli.install`, from tammad's reviewed table). The exact command shows
  before anything runs. At or under the automation dial the click starts it; above the dial, for a
  provider whose terms bind on installing, or when Tamma runs as an administrator, the person
  confirms in a panel first. The installer runs in a terminal the person watches and answers;
  afterwards Tamma reads the tool PATH again and `onInstalled` detects the tool again (the caller
  then goes on to sign-in). Nothing shows for a provider without an official scriptable install.
-->
<script lang="ts">
  import { onMount } from "svelte";
  import { i18n } from "../../../i18n/i18n.svelte";
  import { toTransportError } from "../../../ipc/transport";
  import { normalizeTerminal } from "../../../terminal/session";
  import { openExternal } from "../../../shell/open-external";
  import { daemon } from "../../../stores/daemon.svelte";
  import Icon from "../../primitives/Icon.svelte";
  import ProviderInstallTerminal from "./ProviderInstallTerminal.svelte";
  import {
    argvLine,
    directInstallRequest,
    installRequest,
    needsConfirmation,
    normalizeInstallPlan,
    type InstallPlan,
  } from "./providerInstall";

  let {
    driver,
    toolLabel,
    disabled = false,
    onInstalled,
  }: {
    driver: string;
    toolLabel: string;
    disabled?: boolean;
    /** Detects the tool again after the installer exits. */
    onInstalled: () => Promise<void>;
  } = $props();

  let plan = $state<InstallPlan | null>(null);
  let phase = $state<"idle" | "confirm" | "starting" | "running" | "direct_running" | "checking" | "after">("idle");
  let pendingMode = $state<"terminal" | "direct">("terminal");
  let allowElevation = $state(false);
  let terminalId = $state<string | null>(null);
  let exitCode = $state<number | null>(null);
  /** Why Tamma stopped following the installer's terminal, when it lost it. */
  let lost = $state<string | null>(null);
  /** The check for the tool after the installer failed itself (shown as `error`). */
  let checkFailed = $state(false);
  let error = $state<string | null>(null);

  async function loadPlan(): Promise<void> {
    try {
      plan = normalizeInstallPlan(await daemon.request("daemon_call", { op: { op: "provider_cli_install_plan", driver } }));
    } catch {
      // No official scriptable install here: "How to install" stays on its own.
      plan = null;
    }
  }

  onMount(() => void loadPlan());

  function press(mode: "terminal" | "direct" = "terminal"): void {
    if (!plan) return;
    error = null;
    pendingMode = mode;
    if (needsConfirmation(plan)) {
      allowElevation = false;
      phase = "confirm";
      return;
    }
    if (mode === "direct") {
      void startDirect(false);
    } else {
      void start(false);
    }
  }

  async function startDirect(confirmed: boolean): Promise<void> {
    if (!plan) return;
    terminalId = null;
    lost = null;
    exitCode = null;
    phase = "direct_running";
    error = null;
    try {
      await daemon.request("daemon_call", { op: directInstallRequest(plan, confirmed, allowElevation) });
      await finished(0);
    } catch (e) {
      error = toTransportError(e).message;
      phase = "idle";
      await loadPlan();
    }
  }

  async function start(confirmed: boolean): Promise<void> {
    if (!plan) return;
    phase = "starting";
    error = null;
    try {
      const raw = await daemon.request("daemon_call", { op: installRequest(plan, confirmed, allowElevation) });
      const info = normalizeTerminal((raw as { terminal?: unknown })?.terminal);
      if (!info) throw new Error("The installer did not start.");
      terminalId = info.id;
      phase = "running";
    } catch (e) {
      error = toTransportError(e).message;
      phase = "idle";
      // The dial may have changed since the plan was read: read it again.
      await loadPlan();
    }
  }

  /** The installer exited (or Tamma lost its terminal): read the tool PATH again and detect. */
  async function finished(code: number | null, lostReason: string | null = null): Promise<void> {
    exitCode = code;
    lost = lostReason;
    checkFailed = false;
    error = null;
    phase = "checking";
    try {
      await daemon.request("daemon_call", { op: { op: "provider_tools_refresh", force: true } });
    } catch {
      // Detection reads the install folders again anyway.
    }
    try {
      await onInstalled();
    } catch (e) {
      checkFailed = true;
      error = i18n.t("provider.install.detectFailed", { tool: toolLabel, error: toTransportError(e).message });
    } finally {
      phase = "after";
    }
  }

  /**
   * What happened, while this panel is still showing (the tool wasn't found, or the check for it
   * failed). Never claims "not found" when the check failed: that failure shows on its own.
   */
  function afterMessage(p: InstallPlan): string {
    if (lost !== null) {
      return checkFailed
        ? i18n.t("provider.install.lost", { error: lost })
        : i18n.t("provider.install.lostNotFound", { tool: toolLabel, error: lost });
    }
    if (exitCode !== 0 && exitCode !== null) {
      return p.npm ? i18n.t("provider.install.npmFailed", { code: exitCode }) : i18n.t("provider.install.failed", { code: exitCode });
    }
    return checkFailed ? i18n.t("provider.install.finished") : i18n.t("provider.install.stillMissing", { tool: toolLabel });
  }

  async function openLink(url: string): Promise<void> {
    try {
      await openExternal(url);
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    }
  }
</script>

{#snippet starts(p: InstallPlan)}
  {#if p.argv.length > 0}
    <p class="flex flex-wrap items-baseline gap-1.5 text-2xs text-muted" data-testid="provider-install-argv">
      {i18n.t("provider.install.starts")}
      <code class="font-mono break-all text-faint select-all">{argvLine(p.argv)}</code>
    </p>
  {/if}
{/snippet}

{#if plan}
  {@const p = plan}
  <div class="flex flex-col gap-1.5" data-testid="provider-install">
    {#if phase === "idle" || phase === "after"}
      <div class="flex flex-wrap items-center gap-2">
        <button
          type="button"
          class="btn btn-sm btn-primary !h-8 text-xs"
          data-testid="provider-install-btn"
          disabled={disabled || p.decision === "refuse" || p.missing !== null}
          onclick={() => press("terminal")}
        >
          <Icon name="terminal" size={12} />{i18n.t("provider.install.button", { tool: toolLabel })}
        </button>
        {#if p.directSupported}
          <button
            type="button"
            class="btn btn-sm !h-8 text-xs"
            data-testid="provider-install-direct-btn"
            disabled={disabled || p.decision === "refuse"}
            onclick={() => press("direct")}
          >
            <Icon name="shield" size={12} />{i18n.t("provider.install.directButton")}
          </button>
        {/if}
        <span class="text-2xs text-muted">{i18n.t("provider.install.runs")}</span>
        <code class="font-mono text-2xs break-all text-fg select-all" data-testid="provider-install-command">{p.command}</code>
        {#if p.docsUrl}
          {@const docs = p.docsUrl}
          <button type="button" class="btn btn-sm btn-ghost !h-6 text-2xs" data-testid="provider-install-source" onclick={() => void openLink(docs)}>
            <Icon name="external" size={11} />{i18n.t("provider.install.source", { tool: toolLabel })}
          </button>
        {/if}
      </div>
      {@render starts(p)}
      {#if p.decision === "refuse"}
        <p class="text-xs text-muted" data-testid="provider-install-refused">{i18n.t("provider.install.refused")}</p>
      {:else if p.missing === "npm"}
        <p class="text-xs text-warn" data-testid="provider-install-needs-node">{i18n.t("provider.install.needsNode", { tool: toolLabel })}</p>
      {:else if p.missing === "bash"}
        <p class="text-xs text-warn" data-testid="provider-install-needs-bash">{i18n.t("provider.install.needsBash", { tool: toolLabel })}</p>
      {:else if p.missing === "node_too_old"}
        <p class="text-xs text-warn" data-testid="provider-install-needs-node">
          {p.node?.found
            ? i18n.t("provider.install.needsNewerNode", { tool: toolLabel, required: p.node.required, found: p.node.found })
            : i18n.t("provider.install.needsNewerNodeUnread", { tool: toolLabel, required: p.node?.required ?? "" })}
        </p>
      {/if}
    {:else if phase === "confirm"}
      <div class="flex flex-col gap-2 rounded-lg border border-accent/40 bg-surface-2 p-3 text-xs" data-testid="provider-install-confirm">
        {#if p.decision === "ask"}<p class="text-fg">{i18n.t("provider.install.asks")}</p>{/if}
        {#if pendingMode === "direct"}
          <p class="text-fg" data-testid="provider-install-direct-confirm">
            {i18n.t("provider.install.directConfirm", { tool: toolLabel })}
          </p>
        {:else}
          <code class="block rounded bg-bg px-2 py-1 font-mono text-2xs break-all text-fg select-all" data-testid="provider-install-confirm-command">{p.command}</code>
          {@render starts(p)}
        {/if}
        {#if p.termsOnInstall}
          <p class="text-warn" data-testid="provider-install-terms-notice">{i18n.t("provider.install.termsOnInstall", { tool: toolLabel })}</p>
        {/if}
        {#if p.termsUrl}
          {@const terms = p.termsUrl}
          <button type="button" class="btn btn-sm btn-ghost !h-7 self-start text-2xs" data-testid="provider-install-terms" onclick={() => void openLink(terms)}>
            <Icon name="external" size={11} />{i18n.t("provider.install.terms", { tool: toolLabel })}
          </button>
        {/if}
        {#if p.elevated}
          <p class="text-warn" data-testid="provider-install-elevated">{i18n.t("provider.install.elevated")}</p>
          <label class="flex items-center gap-2">
            <input type="checkbox" bind:checked={allowElevation} data-testid="provider-install-allow-elevation" />
            {i18n.t("provider.install.allowElevation")}
          </label>
        {/if}
        <div class="flex items-center gap-2">
          <button
            type="button"
            class="btn btn-sm btn-primary !h-7 text-2xs"
            data-testid="provider-install-run"
            disabled={disabled || (p.elevated && !allowElevation)}
            onclick={() => void (pendingMode === "direct" ? startDirect(true) : start(true))}
          >
            {i18n.t("provider.install.run")}
          </button>
          <button type="button" class="btn btn-sm btn-ghost !h-7 text-2xs" data-testid="provider-install-cancel" onclick={() => (phase = "idle")}>
            {i18n.t("common.cancel")}
          </button>
        </div>
      </div>
    {/if}

    {#if terminalId && (phase === "running" || phase === "checking" || phase === "after")}
      {#key terminalId}
        <ProviderInstallTerminal
          {terminalId}
          {toolLabel}
          command={p.command}
          onExit={(code) => void finished(code)}
          onLost={(reason) => void finished(null, reason)}
        />
      {/key}
    {/if}
    {#if phase === "direct_running"}
      <p class="text-xs text-muted" role="status" data-testid="provider-install-direct-running">
        {i18n.t("provider.install.directRunning", { tool: toolLabel })}
      </p>
    {:else if phase === "checking"}
      <p class="text-xs text-muted" role="status">{i18n.t("provider.install.checking", { tool: toolLabel })}</p>
    {:else if phase === "after"}
      <p class="text-xs text-warn" role="status" data-testid="provider-install-after">{afterMessage(p)}</p>
    {/if}
    {#if error}<p class="text-xs text-danger" role="alert" data-testid="provider-install-error">{error}</p>{/if}
  </div>
{/if}
