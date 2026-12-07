<script lang="ts">
  import AddProjectPrompt from "../shell/AddProjectPrompt.svelte";
  import { daemon } from "../../stores/daemon.svelte";
  import { streamToOrcItems } from "../../stores/chat-stream";
  import { ui } from "../../stores/ui.svelte";
  import VirtualStream from "../primitives/VirtualStream.svelte";
  import { i18n } from "../../i18n/i18n.svelte";
  import ChatCard from "./ChatCard.svelte";
  import Composer from "./Composer.svelte";
  import OrcRow from "./OrcRow.svelte";
  import { requirements } from "../../requirements/requirements.svelte";
  import { devruns } from "../../devruns/devruns.svelte";
  import { chatCardRows, placeCards, revealTarget, type ChatRow } from "../../workflows/chat-cards";
  const projectId = $derived(daemon.chatProjectId);
  const stream = $derived(projectId ? daemon.chatStreams[projectId] : null);
  const streamItems = $derived(projectId && stream ? streamToOrcItems(projectId, stream) : []);
  // Every live card of the project is a row of the thread, where it happened.
  const cards = $derived(
    chatCardRows({
      requirements: requirements.inProject(projectId),
      devruns: devruns.inProject(projectId),
      approvals: daemon.approvals.filter((a) => a.projectId === projectId),
      callerInfo: daemon.callerInfo.filter((n) => n.projectId === projectId),
    }),
  );
  const items = $derived<ChatRow[]>(placeCards([...daemon.activeThread, ...streamItems], cards));
  // The row that most recently started to wait on the person. When that time grows (a card
  // arrives, or a run stops to ask) the chat brings that row into view; a card that stops
  // waiting never moves the view.
  const reveal = $derived(revealTarget(items));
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
  // The sidebar opens a run: scroll its row into view so the card (mounted only while near the
  // view) can bring itself into focus.
  let focusedRow: string | null = null;
  $effect(() => {
    const id = requirements.focusRun ? `card:requirements:${requirements.focusRun}` : devruns.focusRun ? `card:devrun:${devruns.focusRun}` : null;
    if (id === focusedRow) return;
    if (id && !items.some((row) => row.id === id)) return;
    focusedRow = id;
    if (id) ui.jumpTarget = id;
  });
</script>

<div class="flex h-full min-h-0 flex-col" data-chat-thread>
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
        revealAt={reveal.at}
        revealId={reveal.id}
        scrollToId={ui.jumpTarget}
        onScrolled={() => (ui.jumpTarget = null)}
      >
        {#snippet row(item)}
          {#if item.kind === "chat_card"}
            <ChatCard row={item} />
          {:else}
            <OrcRow {item} />
          {/if}
        {/snippet}
      </VirtualStream>
    {/key}
  {/if}
  <div bind:this={composerWrap} class="shrink-0" data-testid="composer-container">
    <Composer />
  </div>
</div>
