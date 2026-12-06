<script lang="ts">
  import AddProjectPrompt from "../shell/AddProjectPrompt.svelte";
  import { daemon } from "../../stores/daemon.svelte";
  import { streamToOrcItems } from "../../stores/chat-stream";
  import { ui } from "../../stores/ui.svelte";
  import VirtualStream from "../primitives/VirtualStream.svelte";
  import Approvals from "./Approvals.svelte";
  import { i18n } from "../../i18n/i18n.svelte";
  import Composer from "./Composer.svelte";
  import OrcRow from "./OrcRow.svelte";
  import RequirementsCard from "./RequirementsCard.svelte";
  import { requirements } from "../../requirements/requirements.svelte";
  import DevRunCard from "./DevRunCard.svelte";
  import { devruns } from "../../devruns/devruns.svelte";
  import { completionAwaitsPerson, orderForPerson } from "../../workflows/completion";
  const projectId = $derived(daemon.chatProjectId);
  const stream = $derived(projectId ? daemon.chatStreams[projectId] : null);
  const streamItems = $derived(projectId && stream ? streamToOrcItems(projectId, stream) : []);
  const items = $derived(orderForPerson(daemon.activeThread, streamItems));
  // A card that waits on the person ends the thread; each new one scrolls back to it.
  const waiting = $derived(items.at(-1));
  const revealKey = $derived(
    waiting?.kind === "completion" && completionAwaitsPerson(waiting) ? `${waiting.id}:${waiting.at}` : null,
  );
  const gathering = $derived(requirements.inProject(projectId));
  const hunting = $derived(devruns.inProject(projectId));
  const DEFAULT_COMPOSER_HEIGHT = 96;
  let composerWrap = $state<HTMLDivElement | null>(null);
  let composerHeight = $state(DEFAULT_COMPOSER_HEIGHT);

  function readComposerHeight(el: HTMLElement, entry?: ResizeObserverEntry): number {
    const borderBox = entry?.borderBoxSize?.[0]?.blockSize;
    const contentBox = entry?.contentRect?.height;
    const rectHeight = el.getBoundingClientRect?.().height ?? 0;
    const measured = borderBox || contentBox || rectHeight;
    return measured > 0 ? Math.ceil(measured) : DEFAULT_COMPOSER_HEIGHT;
  }

  $effect(() => {
    const el = composerWrap;
    if (!el) return;
    composerHeight = readComposerHeight(el);
    if (typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver((entries) => {
      composerHeight = readComposerHeight(el, entries[0]);
    });
    ro.observe(el);
    return () => ro.disconnect();
  });

  // Opening a thread picks up its requirements runs where they stopped (once per thread and
  // tammad instance).
  $effect(() => {
    if (projectId && requirements.instance) void requirements.resume(projectId);
  });
  // Its debug and coding runs too (tammad keeps them at the step they were at).
  $effect(() => {
    if (projectId && devruns.instance) void devruns.resume(projectId);
  });
</script>

<div class="flex h-full min-h-0 flex-col">
  {#if items.length === 0}
    <div class="flex flex-1 flex-col items-center justify-center gap-1.5 px-6 text-center" data-testid="thread-empty">
      {#if daemon.connection.phase === "connecting"}
        <p class="text-sm text-muted">{i18n.t("chat.connecting")}</p>
      {:else if !daemon.state.projects.some(p => !p.scratch)}
        <AddProjectPrompt />
      {:else}
        <h2 class="text-base font-semibold">What should we work on?</h2>
        <p class="max-w-sm text-[13px] text-muted">{i18n.t("chat.empty")}</p>
      {/if}
    </div>
  {:else}
    {#key projectId}
      <VirtualStream {items} label={i18n.t("chat.message")} class="pt-2" testId="orc-stream"
        estimateSize={52}
        bottomPadding={composerHeight}
        resetScrollKey={daemon.projectSelectSeq}
        {revealKey}
        scrollToId={ui.jumpTarget}
        onScrolled={() => (ui.jumpTarget = null)}
      >
        {#snippet row(item)}
          <OrcRow {item} />
        {/snippet}
      </VirtualStream>
    {/key}
  {/if}
  <div class="thread-col max-h-[45%] shrink-0 overflow-auto">
    {#each gathering as run (run.runId)}
      <RequirementsCard {run} />
    {/each}
    {#each hunting as run (run.runId)}
      <DevRunCard {run} />
    {/each}
    <Approvals projectId={daemon.chatProjectId} />
  </div>
  <div bind:this={composerWrap} class="shrink-0" data-testid="composer-container">
    <Composer />
  </div>
</div>
