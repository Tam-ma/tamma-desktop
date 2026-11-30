<script lang="ts">
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import VirtualStream from "../primitives/VirtualStream.svelte";
  import Approvals from "./Approvals.svelte";
  import { i18n } from "../../i18n/i18n.svelte";
  import Composer from "./Composer.svelte";
  import OrcRow from "./OrcRow.svelte";
</script>

<div class="flex h-full min-h-0 flex-col">
  {#if daemon.activeThread.length === 0}
    <div class="flex flex-1 items-center justify-center text-muted">
      {daemon.connection.phase === "connecting" ? i18n.t("chat.connecting") : i18n.t("chat.empty")}
    </div>
  {:else}
    <VirtualStream items={daemon.activeThread} label={i18n.t("chat.message")} class="flex-1 py-2" testId="orc-stream"
      estimateSize={52}
      scrollToId={ui.jumpTarget}
      onScrolled={() => (ui.jumpTarget = null)}
    >
      {#snippet row(item)}
        <OrcRow {item} />
      {/snippet}
    </VirtualStream>
  {/if}
  <Approvals projectId={daemon.chatProjectId} />
  <Composer />
</div>
