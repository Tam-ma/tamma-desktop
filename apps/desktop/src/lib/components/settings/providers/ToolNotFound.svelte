<!--
  @component
  What a person sees when Tamma can't find a provider's command-line tool: what is missing
  (or that only its desktop app is installed), a link to the tool's official install steps (from
  the reviewed table in `providerDriverMeta`, never from the network), **Install** where the
  provider has an official scriptable install here ([`ProviderInstall`]), and "Choose the file…"
  for a tool installed somewhere unusual. "Detect", beside it, checks again after installing.
  Where Tamma looked goes to the log (`provider lookup`), not here.
-->
<script lang="ts">
  import { i18n } from "../../../i18n/i18n.svelte";
  import { openExternal } from "../../../shell/open-external";
  import ProviderInstall from "./ProviderInstall.svelte";
  import { installDocsFor } from "./providerDriverMeta";
  import type { ProviderDetection } from "./providerStatus";

  interface Props {
    detection: ProviderDetection;
    /** The tool's name for people, e.g. "Antigravity". */
    toolLabel: string;
    disabled?: boolean;
    /** "Choose the file…" (person-only); hidden when not given. */
    onChooseFile?: () => void;
    /** Detects the tool again after **Install**; Install is hidden when not given. */
    onInstalled?: () => Promise<void>;
  }

  let { detection, toolLabel, disabled = false, onChooseFile, onInstalled }: Props = $props();

  const docs = $derived(installDocsFor(detection.driver));
  let docsError = $state<string | null>(null);
  const specificDetail = $derived.by(() => {
    if (detection.appInstalled) return null;
    const detail = detection.authDetail.trim();
    if (
      !detail
      || detail.includes("wasn't found on this computer")
      || detail.includes("Tamma looked in")
      || detail.includes("CLI not found on PATH")
    ) {
      return null;
    }
    return detail;
  });

  async function openDocs(url: string): Promise<void> {
    docsError = null;
    try {
      await openExternal(url);
    } catch (e) {
      docsError = e instanceof Error ? e.message : String(e);
    }
  }
</script>

<div class="flex flex-col gap-1.5" data-testid="provider-tool-not-found">
  {#if detection.appInstalled}
    <p class="text-xs text-fg" data-testid="provider-app-without-cli">
      {i18n.t("provider.tool.appWithoutCli", { app: toolLabel, tool: detection.binaryName })}
    </p>
  {:else if specificDetail}
    <p class="text-xs text-warn" data-testid="provider-not-found-detail">
      {specificDetail}
    </p>
  {/if}
  <div class="flex flex-wrap items-center gap-2">
    {#if docs}
      <button
        type="button"
        class="btn btn-sm !h-8 text-xs"
        data-testid="provider-install-docs"
        onclick={() => void openDocs(docs)}
      >
        {i18n.t("provider.tool.installDocs", { tool: toolLabel })}
      </button>
    {/if}
    {#if onChooseFile}
      <button
        type="button"
        class="btn btn-sm !h-8 text-xs"
        {disabled}
        data-testid="provider-binary-choose"
        onclick={() => onChooseFile?.()}
      >
        {i18n.t("provider.tool.chooseFile")}
      </button>
    {/if}
  </div>
  {#if onInstalled}
    <ProviderInstall driver={detection.driver} {toolLabel} {disabled} {onInstalled} />
  {/if}
  {#if docsError}<p class="text-xs text-danger">{docsError}</p>{/if}
</div>
