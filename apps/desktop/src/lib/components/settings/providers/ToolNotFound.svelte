<!--
  @component
  What a person sees when Tamma can't find a provider's command-line tool: what is missing
  (or that only its desktop app is installed), every folder Tamma looked in, a link to the
  tool's official install steps (from the reviewed table in `providerDriverMeta`, never from
  the network), and "Choose the file…" for a tool installed somewhere unusual. "Detect", beside
  it, checks again after installing.
-->
<script lang="ts">
  import { i18n } from "../../../i18n/i18n.svelte";
  import { openExternal } from "../../../shell/open-external";
  import { installDocsFor } from "./providerDriverMeta";
  import type { ProviderDetection } from "./providerStatus";

  interface Props {
    detection: ProviderDetection;
    /** The tool's name for people, e.g. "Antigravity". */
    toolLabel: string;
    disabled?: boolean;
    /** "Choose the file…" (person-only); hidden when not given. */
    onChooseFile?: () => void;
  }

  let { detection, toolLabel, disabled = false, onChooseFile }: Props = $props();

  const docs = $derived(installDocsFor(detection.driver));
  let docsError = $state<string | null>(null);

  async function openDocs(): Promise<void> {
    if (!docs) return;
    docsError = null;
    try {
      await openExternal(docs);
    } catch (e) {
      docsError = e instanceof Error ? e.message : String(e);
    }
  }
</script>

<div class="flex flex-col gap-1.5" data-testid="provider-binary-searched">
  {#if detection.appInstalled}
    <p class="text-xs text-fg" data-testid="provider-app-without-cli">
      {i18n.t("provider.tool.appWithoutCli", { app: toolLabel, tool: detection.binaryName })}
    </p>
  {/if}
  {#if detection.searched?.length}
    <p class="text-xs text-muted">{i18n.t("provider.tool.lookedIn")}</p>
    <ul class="max-h-32 overflow-auto rounded border border-line px-2 py-1 font-mono text-2xs text-muted">
      {#each detection.searched as dir (dir)}
        <li class="truncate" title={dir}>{dir}</li>
      {/each}
    </ul>
  {/if}
  <div class="flex flex-wrap items-center gap-2">
    {#if docs}
      <button
        type="button"
        class="btn btn-sm !h-8 text-xs"
        data-testid="provider-install-docs"
        onclick={() => void openDocs()}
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
  {#if docsError}<p class="text-xs text-danger">{docsError}</p>{/if}
</div>
