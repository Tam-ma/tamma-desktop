<script lang="ts">
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import VirtualStream from "../primitives/VirtualStream.svelte";
  import Approvals from "./Approvals.svelte";
  import { i18n } from "../../i18n/i18n.svelte";
  import Composer from "./Composer.svelte";
  import OrcRow from "./OrcRow.svelte";
  const stream = $derived(daemon.chatProjectId ? daemon.chatStreams[daemon.chatProjectId] : null);
  // A proposed tool appears as its own activity row once the daemon accepts the JSON line.
  function visibleText(line: string) {
    const trimmed = line.trimStart();
    return trimmed.length > 0 && !'{"tool"'.startsWith(trimmed) && !/^\{\s*"tool"\s*:/.test(trimmed);
  }
  const prose = $derived(stream?.text.split("\n").filter(visibleText).join("\n").trim());
  const items = $derived(stream && prose
    ? [...daemon.activeThread, { kind: "message" as const, id: stream.turn, role: "orc" as const, author: "Tamma", at: Date.now(), streaming: true, text: prose }]
    : daemon.activeThread);
</script>

<div class="flex h-full min-h-0 flex-col">
  {#if daemon.activeThread.length === 0}
    <div class="flex flex-1 flex-col items-center justify-center gap-1.5 px-6 text-center" data-testid="thread-empty">
      {#if daemon.connection.phase === "connecting"}
        <p class="text-sm text-muted">{i18n.t("chat.connecting")}</p>
      {:else}
        <h2 class="text-base font-semibold">What should we work on?</h2>
        <p class="max-w-sm text-[13px] text-muted">{i18n.t("chat.empty")}</p>
      {/if}
    </div>
  {:else}
    <VirtualStream {items} label={i18n.t("chat.message")} class="flex-1 pt-2 pb-4" testId="orc-stream"
      estimateSize={52}
      scrollToId={ui.jumpTarget}
      onScrolled={() => (ui.jumpTarget = null)}
    >
      {#snippet row(item)}
        <OrcRow {item} />
      {/snippet}
    </VirtualStream>
  {/if}
  <div class="thread-col max-h-[45%] shrink-0 overflow-auto"><Approvals projectId={daemon.chatProjectId} /></div>
  <Composer />
</div>
