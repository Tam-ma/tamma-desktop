<!--
  @component
  Settings → Advanced → Command-line tool ("Tools on this computer"): shows whether
  Tamma found the non-provider command-line tools it needs (`git`, `node`, `npm`, `gh`).
  Whenever a tool is missing, renders its official per-OS install docs and package-manager
  commands via `ToolInstallHelp` without ever auto-running an installer.
-->
<script lang="ts">
  import { onMount, untrack } from "svelte";
  import { i18n } from "../../i18n/i18n.svelte";
  import type { SystemToolDetection } from "../../ipc/types";
  import { daemon } from "../../stores/daemon.svelte";
  import {
    CORE_SYSTEM_TOOL_IDS,
    SYSTEM_TOOL_INSTALLS,
    type SystemToolId,
  } from "../../tools/install-links";
  import Icon from "../primitives/Icon.svelte";
  import ToolInstallHelp from "../tools/ToolInstallHelp.svelte";
  import { refreshTools, TOOLS_REFRESHED_EVENT } from "./providers/toolRefresh";

  let detections = $state<SystemToolDetection[] | null>(null);
  let loading = $state(true);
  let error = $state<string | null>(null);

  async function detect(): Promise<void> {
    loading = true;
    error = null;
    try {
      detections = await daemon.request("detect_system_tools", {
        tools: [...CORE_SYSTEM_TOOL_IDS],
      });
    } catch {
      error = i18n.t("tool.system.loadError");
    } finally {
      loading = false;
    }
  }

  async function checkAgain(): Promise<void> {
    loading = true;
    await refreshTools(true);
    await detect();
  }

  $effect(() => {
    untrack(() => {
      void detect();
    });
  });

  onMount(() => {
    const onRefreshed = () => void detect();
    window.addEventListener(TOOLS_REFRESHED_EVENT, onRefreshed);
    return () => window.removeEventListener(TOOLS_REFRESHED_EVENT, onRefreshed);
  });

  function specFor(id: string) {
    return Object.hasOwn(SYSTEM_TOOL_INSTALLS, id) ? SYSTEM_TOOL_INSTALLS[id as SystemToolId] : null;
  }
</script>

<div class="card flex flex-col gap-3 p-4 text-xs" data-testid="system-tools-panel">
  <div class="flex items-start justify-between gap-3">
    <div>
      <h3 class="text-[13px] font-semibold text-fg">{i18n.t("tool.system.title")}</h3>
      <p class="mt-0.5 text-muted">{i18n.t("tool.system.summary")}</p>
    </div>
    <button
      type="button"
      class="btn btn-sm btn-ghost shrink-0"
      disabled={loading}
      data-testid="system-tools-refresh"
      onclick={() => void checkAgain()}
    >
      <Icon name="refresh" size={12} />{loading ? i18n.t("tool.system.checking") : i18n.t("provider.tool.checkAgain")}
    </button>
  </div>

  {#if loading && !detections}
    <p class="text-muted" role="status">{i18n.t("tool.system.checking")}</p>
  {:else if error}
    <p class="rounded-lg border border-danger/40 bg-danger/10 px-3 py-2 text-xs text-danger" role="alert">
      {error}
    </p>
  {:else if detections}
    <ul class="divide-y divide-line rounded-lg border border-line bg-surface-2/40">
      {#each detections as item (item.id)}
        {@const spec = specFor(item.id)}
        <li class="flex flex-col gap-2 px-3 py-2.5" data-testid="system-tool-row-{item.id}" data-installed={item.installed}>
          <div class="flex flex-wrap items-center justify-between gap-2">
            <div class="flex items-center gap-2">
              <span
                class="inline-block size-2 rounded-full {item.installed ? 'bg-ok' : 'bg-danger'}"
              ></span>
              <span class="font-medium text-fg">{spec?.label ?? item.id}</span>
              <code class="font-mono text-2xs text-muted" dir="ltr">{item.binaryName}</code>
            </div>
            <span class="chip !h-5 text-2xs {item.installed ? 'text-ok' : 'text-warn'}">
              {item.installed ? i18n.t("tool.system.installed") : i18n.t("tool.system.notFound")}
            </span>
          </div>

          {#if item.installed && item.binaryPath}
            <p class="truncate font-mono text-2xs text-muted" dir="ltr" title={item.binaryPath}>
              {item.binaryPath}
            </p>
          {:else if !item.installed && spec}
            <ToolInstallHelp tool={spec.id} searched={item.searched} />
          {/if}
        </li>
      {/each}
    </ul>
  {/if}
</div>
