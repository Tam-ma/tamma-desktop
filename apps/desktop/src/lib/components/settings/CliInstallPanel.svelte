<!--
  Settings → Advanced → Command-line tool: installs the bundled `tamma` binary
  onto PATH per OS (macOS symlink to ~/.local/bin or /usr/local/bin, Linux to
  ~/.local/bin, Windows user PATH). Always asks before changing PATH or links.
-->
<script lang="ts">
  import { untrack } from "svelte";
  import type { CliInstallResult, CliInstallStatus } from "../../ipc/types";
  import { daemon } from "../../stores/daemon.svelte";
  import Icon from "../primitives/Icon.svelte";
  import SystemToolsPanel from "./SystemToolsPanel.svelte";

  let status = $state<CliInstallStatus | null>(null);
  let loading = $state(true);
  let selectedTarget = $state("local_bin");
  let confirming = $state(false);
  let installing = $state(false);
  let result = $state<CliInstallResult | null>(null);
  let error = $state<string | null>(null);

  const selectedOption = $derived(
    status?.targetOptions.find((t) => t.id === selectedTarget) ?? status?.targetOptions[0] ?? null,
  );

  async function refresh(): Promise<void> {
    loading = true;
    error = null;
    try {
      const next = await daemon.request("cli_install_status", {});
      status = next;
      if (next.targetOptions.length > 0 && !next.targetOptions.some((t) => t.id === selectedTarget)) {
        selectedTarget = next.targetOptions[0]!.id;
      }
    } catch (e) {
      error = e instanceof Error ? e.message : "Could not check command-line tool status.";
    } finally {
      loading = false;
    }
  }

  async function confirmInstall(): Promise<void> {
    installing = true;
    error = null;
    try {
      result = await daemon.request("cli_install", {
        ...(selectedOption ? { target: selectedOption.id } : {}),
        confirmed: true,
      });
      confirming = false;
      await refresh();
    } catch (e) {
      error = e instanceof Error ? e.message : "Could not install the command-line tool.";
    } finally {
      installing = false;
    }
  }

  $effect(() => {
    untrack(() => {
      void refresh();
    });
  });
</script>

<section class="mx-auto flex max-w-[44rem] flex-col gap-3 px-6 pb-6" data-testid="cli-install-panel">
  <div class="card flex flex-col gap-3 p-4 text-xs">
    <div class="flex items-start justify-between gap-3">
      <div class="flex items-start gap-2.5">
        <Icon name="terminal" size={16} class="mt-0.5 text-muted" />
        <div>
          <h3 class="text-[13px] font-semibold text-fg">Install command-line tool</h3>
          <p class="mt-0.5 text-muted">
            Put the <code class="font-mono">tamma</code> command on your PATH so you can use it from any terminal.
          </p>
        </div>
      </div>
      {#if status?.installed}
        <span class="chip !h-5 text-2xs text-ok">Installed</span>
      {/if}
    </div>

    {#if loading && !status}
      <p class="text-muted" role="status">Checking command-line tool…</p>
    {:else if status}
      <dl class="divide-y divide-line rounded-lg border border-line bg-surface-2 px-3 text-xs">
        <div class="flex items-center justify-between gap-3 py-2">
          <dt class="text-muted">Status</dt>
          <dd class="font-mono text-2xs">
            {#if status.installed && status.installedPath}
              Installed at {status.installedPath}
            {:else}
              Not installed on PATH
            {/if}
          </dd>
        </div>
        {#if status.bundledPath}
          <div class="flex items-center justify-between gap-3 py-2">
            <dt class="text-muted">App binary</dt>
            <dd class="truncate font-mono text-2xs text-muted">{status.bundledPath}</dd>
          </div>
        {/if}
      </dl>

      {#if status.targetOptions.length > 1}
        <fieldset class="flex flex-col gap-1.5">
          <legend class="font-medium text-fg">Install location</legend>
          {#each status.targetOptions as opt (opt.id)}
            <label class="flex cursor-pointer items-start gap-2 rounded-lg border border-line bg-surface-2 px-3 py-2 hover:border-border">
              <input
                type="radio"
                name="cli-install-target"
                value={opt.id}
                data-testid="cli-install-target-{opt.id}"
                checked={selectedTarget === opt.id}
                onchange={() => (selectedTarget = opt.id)}
                class="mt-0.5"
              />
              <span>
                <span class="block font-mono text-xs font-medium text-fg">{opt.label}</span>
                <span class="block text-2xs text-muted">{opt.description}</span>
              </span>
            </label>
          {/each}
        </fieldset>
      {:else if selectedOption}
        <p class="text-2xs text-muted">
          Destination: <span class="font-mono text-fg">{selectedOption.label}</span> — {selectedOption.description}.
        </p>
      {/if}

      {#if status.installed && status.pathHint && !result}
        <p class="rounded-lg bg-surface-2 px-3 py-2 text-2xs text-muted">
          {status.pathHint}
        </p>
      {/if}

      {#if !status.bundledAvailable}
        <p class="rounded-lg bg-surface-2 px-3 py-2 text-2xs text-muted">
          The bundled <code class="font-mono">tamma</code> binary is included in packaged app releases.
        </p>
      {/if}

      {#if confirming}
        <div class="rounded-lg border border-line bg-surface-2 p-3" data-testid="cli-install-confirm">
          <p class="font-medium text-fg">
            {status.platform === "windows"
              ? "Add Tamma's binary folder to your Windows user PATH?"
              : `Link tamma to ${selectedOption?.label ?? "~/.local/bin/tamma"}?`}
          </p>
          <p class="mt-1 text-2xs text-muted">
            {selectedOption?.id === "usr_local_bin"
              ? "macOS may ask for your administrator password to write to /usr/local/bin."
              : "You can remove this link or PATH entry at any time."}
          </p>
          <div class="mt-2.5 flex items-center gap-2">
            <button
              type="button"
              class="btn btn-sm btn-primary"
              disabled={installing}
              data-testid="cli-install-confirm-button"
              onclick={() => void confirmInstall()}
            >
              {installing ? "Installing…" : "Confirm install"}
            </button>
            <button
              type="button"
              class="btn btn-sm btn-ghost"
              disabled={installing}
              data-testid="cli-install-cancel"
              onclick={() => (confirming = false)}
            >
              Cancel
            </button>
          </div>
        </div>
      {:else}
        <div class="flex items-center gap-2">
          <button
            type="button"
            class="btn btn-sm btn-primary"
            disabled={!status.bundledAvailable || installing}
            data-testid="cli-install-button"
            onclick={() => (confirming = true)}
          >
            {status.installed ? "Reinstall command-line tool" : "Install command-line tool"}
          </button>
        </div>
      {/if}

      {#if result}
        <div class="rounded-lg border border-ok/40 bg-ok/10 px-3 py-2 text-xs text-ok" role="status">
          <p>{result.message}</p>
          {#if result.pathHint}
            <p class="mt-1 font-mono text-2xs text-fg" dir="ltr">{result.pathHint}</p>
          {/if}
        </div>
      {/if}

      {#if error}
        <p class="rounded-lg border border-danger/40 bg-danger/10 px-3 py-2 text-xs text-danger" role="alert">
          {error}
        </p>
      {/if}
    {/if}
  </div>

  <SystemToolsPanel />
</section>
