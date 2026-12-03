<!--
  Work waiting on its `tamma/` branch: Tamma never merges into the person's own checkout, so
  it shows the message and the plain git command to copy.
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import { copyText } from "../../shell/handoff";

  let { message, command }: { message: string; command: string } = $props();

  let copied = $state(false);

  async function copy(): Promise<void> {
    if (!(await copyText(command))) return;
    copied = true;
    setTimeout(() => {
      copied = false;
    }, 1500);
  }
</script>

<div class="flex flex-col gap-1.5" data-testid="ready-to-merge">
  {#if message}
    <p class="text-muted" data-testid="ready-to-merge-message">{message}</p>
  {/if}
  <div class="flex min-w-0 items-center gap-2">
    <code class="min-w-0 truncate rounded bg-surface-2 px-1.5 py-0.5 font-mono text-2xs text-fg" data-testid="ready-to-merge-command">{command}</code>
    <button
      type="button"
      class="btn btn-sm btn-ghost !h-6 shrink-0 !px-2 text-2xs"
      onclick={() => void copy()}
      data-testid="ready-to-merge-copy"
    >
      {copied ? i18n.t("merge.copied") : i18n.t("merge.copy")}
    </button>
  </div>
</div>
