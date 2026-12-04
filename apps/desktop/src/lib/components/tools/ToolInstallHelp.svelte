<!--
  @component
  Install guidance for a non-provider command-line tool Tamma couldn't find (git, node, npm,
  gh, …): official HTTPS install docs from the compiled-in `SYSTEM_TOOL_INSTALLS` table
  (never fetched from the network), per-OS vendor package-manager commands to copy (or text
  only on Linux), where Tamma looked, and an optional person-only "Choose the file…".
  Never runs an install command on its own.
-->
<script lang="ts">
  import { tick } from "svelte";
  import { i18n } from "../../i18n/i18n.svelte";
  import { copyText } from "../../shell/handoff";
  import { openExternal } from "../../shell/open-external";
  import { daemon } from "../../stores/daemon.svelte";
  import {
    resolveToolOs,
    systemToolInstallFor,
    type SystemToolId,
    type ToolOs,
  } from "../../tools/install-links";
  import Icon from "../primitives/Icon.svelte";

  interface Props {
    tool: SystemToolId;
    /** Override OS (defaults to the connected host's OS). */
    os?: ToolOs | undefined;
    /** Folders Tamma looked in when the tool wasn't found. */
    searched?: readonly string[] | undefined;
    /** Person-only "Choose the file…"; hidden when not given. */
    onChooseFile?: (() => void) | undefined;
    disabled?: boolean;
    compact?: boolean;
  }

  let {
    tool,
    os = undefined,
    searched = undefined,
    onChooseFile = undefined,
    disabled = false,
    compact = false,
  }: Props = $props();

  const resolvedOs = $derived(os ?? resolveToolOs(daemon.connection.platform));
  const info = $derived(systemToolInstallFor(tool, resolvedOs));
  const allTextOnly = $derived(
    !!info && info.entry.commands.length > 0 && info.entry.commands.every((c) => c.textOnly === true),
  );

  let docsError = $state<string | null>(null);
  let copiedCommand = $state<string | null>(null);
  let copyStatus = $state<string | null>(null);
  let copyFailed = $state(false);
  let copyTimer: ReturnType<typeof setTimeout> | null = null;
  let copySeq = 0;

  $effect(() => () => {
    copySeq += 1;
    if (copyTimer !== null) {
      clearTimeout(copyTimer);
      copyTimer = null;
    }
  });

  async function openDocs(): Promise<void> {
    if (!info) return;
    docsError = null;
    try {
      await openExternal(info.entry.docsUrl);
    } catch (e) {
      docsError = e instanceof Error ? e.message : String(e);
    }
  }

  async function copyCommand(command: string): Promise<void> {
    const seq = ++copySeq;
    if (copyTimer !== null) {
      clearTimeout(copyTimer);
      copyTimer = null;
    }
    copyStatus = null;
    copyFailed = false;
    await tick();
    if (seq !== copySeq) return;
    const ok = await copyText(command);
    if (seq !== copySeq) return;
    if (!ok) {
      copiedCommand = null;
      copyFailed = true;
      copyStatus = i18n.t("tool.install.copyFailedStatus", { command });
      return;
    }
    copiedCommand = command;
    copyFailed = false;
    copyStatus = i18n.t("tool.install.copiedStatus", { command });
    copyTimer = setTimeout(() => {
      if (seq === copySeq && copiedCommand === command) {
        copiedCommand = null;
        copyStatus = null;
      }
      copyTimer = null;
    }, 1500);
  }
</script>

{#if info}
  <div
    class="flex flex-col {compact ? 'gap-1.5 rounded-lg border border-line bg-surface-2/60 p-2.5' : 'gap-2'} text-xs"
    data-testid="tool-install-help-{tool}"
    data-tool={tool}
    data-os={resolvedOs}
  >
    {#if searched?.length}
      <p class="text-xs text-muted">{i18n.t("provider.tool.lookedIn")}</p>
      <ul class="max-h-28 overflow-auto rounded border border-line px-2 py-1 font-mono text-2xs text-muted" dir="ltr">
        {#each searched as dir (dir)}
          <li class="truncate" title={dir}>{dir}</li>
        {/each}
      </ul>
    {/if}

    <div class="flex flex-wrap items-center gap-2">
      <button
        type="button"
        class="btn btn-sm {compact ? '!h-7' : '!h-8'} text-xs"
        data-testid="tool-install-docs-{tool}"
        data-href={info.entry.docsUrl}
        onclick={() => void openDocs()}
      >
        <span>{i18n.t("tool.install.docs", { tool: info.spec.label })}</span>
        <Icon name="external" size={11} />
      </button>

      {#if onChooseFile}
        <button
          type="button"
          class="btn btn-sm {compact ? '!h-7' : '!h-8'} text-xs"
          {disabled}
          data-testid="tool-choose-file-{tool}"
          onclick={() => onChooseFile?.()}
        >
          {i18n.t("provider.tool.chooseFile")}
        </button>
      {/if}
    </div>

    {#if info.entry.commands.length > 0}
      <div class="flex flex-col gap-1" data-testid="tool-install-commands-{tool}">
        <p class="text-2xs text-muted">
          {allTextOnly ? i18n.t("tool.install.linuxHint") : i18n.t("tool.install.runInTerminal")}
        </p>
        <ul class="flex flex-col gap-1">
          {#each info.entry.commands as item (item.command)}
            <li class="flex flex-wrap items-center gap-1.5">
              <span class="text-2xs text-faint">{i18n.t(item.labelKey)}:</span>
              <code
                dir="ltr"
                class="rounded bg-surface-2 px-1.5 py-0.5 font-mono text-2xs text-fg select-all"
                data-testid="tool-install-command-{tool}"
              >{item.command}</code>
              {#if !item.textOnly}
                <button
                  type="button"
                  class="btn btn-sm btn-ghost !h-6 !px-2 text-2xs"
                  aria-label={i18n.t("tool.install.copyCommandAria", { tool: info.spec.label, command: item.command })}
                  data-testid="tool-install-copy-{tool}"
                  onclick={() => void copyCommand(item.command)}
                >
                  {copiedCommand === item.command ? i18n.t("tool.install.copied") : i18n.t("tool.install.copy")}
                </button>
              {/if}
            </li>
          {/each}
        </ul>
        <p
          class={copyFailed ? "text-2xs text-warn" : "sr-only"}
          role="status"
          aria-live="polite"
          data-testid="tool-install-copy-status-{tool}"
        >
          {copyStatus ?? ""}
        </p>
      </div>
    {/if}

    {#if docsError}
      <p class="text-xs text-danger" role="alert">{docsError}</p>
    {/if}
  </div>
{/if}
