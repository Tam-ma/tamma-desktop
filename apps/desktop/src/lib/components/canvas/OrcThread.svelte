<script lang="ts">
  import AddProjectPrompt from "../shell/AddProjectPrompt.svelte";
  import { daemon } from "../../stores/daemon.svelte";
  import { streamToOrcItems } from "../../stores/chat-stream";
  import { ui } from "../../stores/ui.svelte";
  import VirtualStream from "../primitives/VirtualStream.svelte";
  import { i18n } from "../../i18n/i18n.svelte";
  import ChatCard from "./ChatCard.svelte";
  import { untrack } from "svelte";
  import { gitPrograms } from "../../settings/git-programs.svelte";
  import { projectClaude } from "../../settings/project-claude.svelte";
  import Composer from "./Composer.svelte";
  import OrcRow from "./OrcRow.svelte";
  import { requirements } from "../../requirements/requirements.svelte";
  import { devruns } from "../../devruns/devruns.svelte";
  import { tammaAi } from "../../brain/brain.svelte";
  import { blocksV1Cards } from "../../workflows/blocks-v1-cards.svelte";
  import { chatCardRows, placeCards, waitingRows, type ChatRow } from "../../workflows/chat-cards";
  import ThreadBlockedInstallNotice from "../dock/ThreadBlockedInstallNotice.svelte";
  const projectId = $derived(daemon.chatProjectId);
  const subThreadIds = $derived(daemon.projectSubThreads.map((s) => s.id));
  const stream = $derived(projectId ? daemon.chatStreams[projectId] : null);
  const streamItems = $derived(projectId && stream ? streamToOrcItems(projectId, stream) : []);
  // Every live card of the project is a row of the thread, where it happened.
  const cards = $derived(
    chatCardRows({
      requirements: requirements.inProject(projectId),
      devruns: devruns.inProject(projectId),
      approvals: daemon.approvals.filter((a) => a.projectId === projectId),
      callerInfo: daemon.callerInfo.filter((n) => n.projectId === projectId),
      gitPrograms: projectId && gitPrograms.waits(projectId) ? { projectId, fingerprint: gitPrograms.standings[projectId]?.fingerprint ?? "" } : null,
      claudeExtensions: projectId && projectClaude.waits(projectId) ? { projectId, fingerprint: projectClaude.standings[projectId]?.fingerprint ?? "" } : null,
    }),
  );
  const blocksV1Items = $derived(blocksV1Cards.inProject(projectId));
  const items = $derived<ChatRow[]>(
    placeCards([...daemon.activeThread, ...streamItems], [...cards, ...blocksV1Items]),
  );
  // The rows waiting on the person. One that newly waits (a card arrives, or a run stops to
  // ask) is brought into view, whatever its time; a card that stops waiting never moves the view.
  const waiting = $derived(
    waitingRows(items, tammaAi.waits, undefined, daemon.activeProject?.pendingQuestion?.id),
  );
  // The docked composer sits below the stream, not over it, so the thread needs only a little
  // breathing room above the composer's divider, not room for the whole box.
  const COMPOSER_CLEARANCE_PX = 24;

  // Opening a thread picks up its requirements runs where they stopped (once per thread and
  // tammad instance).
  $effect(() => {
    if (projectId && requirements.instance) void requirements.resume(projectId);
  });
  // A step can have stopped for the programs the project's own Git settings name: looked at when
  // the thread opens and whenever something new is said or done in it.
  const said = $derived(daemon.activeThread.length);
  $effect(() => {
    void said;
    const id = projectId;
    if (id && daemon.connection.phase === "connected") {
      untrack(() => {
        void gitPrograms.load(id);
        void projectClaude.load(id);
      });
    }
  });
  // Its debug and coding runs too (tammad keeps them at the step they were at).
  $effect(() => {
    if (projectId && devruns.instance) void devruns.resume(projectId);
  });
  // Daemon-persisted `blocks.v1` open cards for the signed-in account (CC8): cleared immediately
  // on disconnect, sign-out, missing stable account id, or account switch.
  let lastBlocksV1AccountKey: string | null = null;
  $effect(() => {
    void said;
    void projectId;
    const signedIn = Boolean(tammaAi.status?.signedIn);
    const accountId = signedIn ? (tammaAi.status?.accountId ?? null) : null;
    if (daemon.connection.phase !== "connected" || !signedIn || !accountId) {
      lastBlocksV1AccountKey = null;
      blocksV1Cards.clear();
      return;
    }
    if (accountId !== lastBlocksV1AccountKey) {
      lastBlocksV1AccountKey = accountId;
      blocksV1Cards.clear();
    }
    untrack(() => void blocksV1Cards.refresh());
    const timer = setInterval(() => {
      void blocksV1Cards.refresh();
    }, 3_000);
    return () => clearInterval(timer);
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
  {#if projectId}
    <ThreadBlockedInstallNotice {projectId} excludeThreadIds={subThreadIds} />
  {/if}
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
        bottomPadding={COMPOSER_CLEARANCE_PX}
        resetScrollKey={daemon.projectSelectSeq}
        {waiting}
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
  <div class="shrink-0" data-testid="composer-container">
    <Composer />
  </div>
</div>
