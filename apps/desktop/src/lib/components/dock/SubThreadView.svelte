<script lang="ts">
  import { plainText } from "../../text-entry";
  import { obj } from "../../ipc/daemon-ops";
  import { normalizeTurnPage } from "../../usage/provider-setup";
  import { readableOutput } from "../../lawh/document-view";
  import { i18n } from "../../i18n/i18n.svelte";
  import ReviewThread from "../review/ReviewThread.svelte";
  import Icon from "../primitives/Icon.svelte";
  import TamStamp from "../primitives/TamStamp.svelte";
  import type { SubThread } from "../../ipc/types";
  import { daemon } from "../../stores/daemon.svelte";
  import { dockStatusLabel, isLeadAllDone, plainDockErrorReason } from "../../workflows/completion";
  import VirtualStream from "../primitives/VirtualStream.svelte";

  let { sub }: { sub: SubThread } = $props();
  let text = $state("");
  let status = $state("");
  let sending = $state(false);
  let error = $state<string | null>(null);

  async function steer(): Promise<void> {
    const t = text.trim();
    if (!t || sending) return;
    status = "";
    sending = true;
    error = null;
    try {
      status = await daemon.steerSubThread(sub, t);
      if (text.trim() === t) text = "";
    } catch (e) {
      error = e instanceof Error && e.message === i18n.t("chat.inactive") ? e.message : i18n.t("chat.uncertain");
    } finally {
      sending = false;
    }
  }

  const delivered = $derived(daemon.state.steerReceipts[daemon.lastSteerIds[sub.id] ?? ""] !== undefined);
  const reviewKind = $derived(sub.workflowId && sub.agent.startsWith("reviewer") ? (sub.id.includes(":diff_review") ? "diff" : "plan") : null);
  // Review turns often stream prose followed by a partial or fenced document.
  // Keep direct exchanges and render the committed document once it is available.
  function reviewProse(text: string): string {
    return text.split(/```|[\{\[]/, 1)[0]?.trim() ?? "";
  }
  let liveText = $state("");
  // The child's newest turn is no longer held by the daemon (it keeps only recent finished
  // turns, in memory) or it said nothing: say so rather than leave the panel blank.
  let outputGone = $state(false);
  $effect(() => {
    const id = sub.id;
    const project = sub.projectId;
    // A done or failed child starts no new turn: read what the daemon still holds, then stop.
    const finished = sub.status === "done" || sub.status === "error";
    liveText = "";
    outputGone = false;
    if (reviewKind || !daemon.isLive) return;
    let stopped = false;
    let timer: ReturnType<typeof setTimeout>;
    let turn = "";
    let cursor = 0;
    let drained = false;
    // Returns whether to poll again.
    async function poll(): Promise<boolean> {
      // The daemon lists live and recently finished turns, oldest first. Show this child's
      // newest turn even once it has finished: a view mounted after that (the maximised
      // panel) has no earlier text of its own, and the child's output is often only here.
      const turns = obj(await daemon.call({ op: "provider_turn_list" }))["turns"];
      if (stopped) return false;
      const latest = Array.isArray(turns) ? turns.map(obj).filter((t) => t["sub_thread_id"] === id && t["project_id"] === project).at(-1) : undefined;
      if (!latest || typeof latest["turn_id"] !== "string") {
        // Only mark output unavailable once the sub-agent has actually finished without output;
        // a sub-agent waiting on the user before starting its first turn has not lost any output.
        outputGone = finished && !liveText;
        return !finished;
      }
      if (turn !== latest["turn_id"]) {
        turn = latest["turn_id"];
        cursor = 0;
        drained = false;
        liveText = "";
      }
      // A finished turn never changes once read to its end: only re-list, to notice a new turn.
      if (!drained) {
        const page = normalizeTurnPage(await daemon.call({ op: "provider_turn_events", turn_id: turn, after_seq: cursor, limit: 200 }));
        if (stopped) return false;
        liveText = (liveText + page.events.map((e) => e.text ?? "").join("")).slice(-65536);
        cursor = page.nextAfterSeq;
        drained = page.status !== "running" && !page.hasMore;
      }
      outputGone = drained && !liveText;
      return !(finished && drained);
    }
    function schedule(): void {
      void poll()
        .catch(() => true /* Retry while this child is visible. */)
        .then((again) => {
          if (again && !stopped) timer = setTimeout(schedule, 500);
        });
    }
    schedule();
    return () => {
      stopped = true;
      clearTimeout(timer);
    };
  });

  const review = $derived(daemon.state.threads[sub.projectId]?.find(item => item.kind === "review" && item.workflowId === sub.workflowId && item.reviewKind === reviewKind));
  const leadAllDone = $derived(isLeadAllDone(sub, daemon.projectSubThreads, daemon.state.completions));
  const whoTone = { agent: "text-fg", user: "text-steer", tool: "text-muted font-mono" } as const;
  // Share the dock's one scroll area. A second flex-1 log took half the height
  // even when there were no messages, clipping the review below its heading.
  const reviewWorkflow = $derived(sub.workflowId);
  const reviewVersion = $derived(review?.kind === "review" ? review.version : sub.status);
  const rows = $derived(reviewWorkflow && reviewKind
    ? [{ id: `review:${sub.id}`, review: true as const }, ...sub.lines]
    : sub.lines);
</script>

<div class="flex h-full min-h-0 flex-col" data-testid="subthread-view" data-subthread={sub.id}>
  <div class="flex h-8 shrink-0 items-center gap-2 px-4 text-xs text-muted">
    <span class="font-semibold text-fg">@{sub.agent}</span>
    <span class="min-w-0 truncate">{sub.title}</span>
    <span class="ml-auto flex shrink-0 items-center gap-1" data-testid="subthread-status">
      {#if sub.status === "done"}
        {#if leadAllDone}
          <TamStamp size={18} />
        {:else}
          <span class="font-medium text-ok" aria-label={i18n.t("dock.status.done")} data-testid="dock-subagent-done">✓</span>
        {/if}
      {:else if sub.status === "error"}
        <span class="max-w-64 truncate text-danger" data-testid="dock-error-reason">{plainDockErrorReason(sub)}</span>
      {:else}
        {dockStatusLabel(sub.status)}
      {/if}
    </span>
  </div>
  {#if sub.failure}
    <div class="px-4 py-2 text-xs" role="alert">
      <p>{sub.failure.message}</p>
      <details><summary aria-label="Details" data-testid="subthread-failure-details">Details</summary><code>{sub.failure.code}</code><pre class="whitespace-pre-wrap">{JSON.stringify(sub.failure.details, null, 2)}</pre></details>
    </div>
  {/if}
  {#key sub.id}
    <VirtualStream items={rows} followTail={!reviewKind} label="@{sub.agent} sub-thread output" class="flex-1 px-4 py-1" estimateSize={22}>
      {#snippet row(line)}
        {#if "review" in line}
          {#if reviewWorkflow && reviewKind}
            <div class="[&>details]:my-0 [&>details]:py-1 [&_section]:mt-1 [&_section]:pt-1">
              <ReviewThread workflowId={reviewWorkflow} kind={reviewKind} version={reviewVersion} expanded />
            </div>
          {/if}
        {:else}
          <p class="whitespace-pre-wrap py-0.5 text-xs leading-5 {whoTone[line.who]}">{line.who === "user" ? "you → " : ""}{reviewKind && line.who !== "user" ? reviewProse(line.text) : line.who === "agent" ? readableOutput(line.text) : line.text}</p>
        {/if}
      {/snippet}
    </VirtualStream>
  {/key}
  {#if liveText && !reviewKind}<pre class="min-h-0 max-h-48 overflow-auto whitespace-pre-wrap px-4 text-xs">{readableOutput(liveText, true)}</pre>{/if}
  {#if sub.status === "waiting" && sub.lines.length === 0 && !liveText && !reviewKind}<p class="shrink-0 px-4 py-2 text-xs text-muted" role="status" data-testid="subthread-waiting-start">{i18n.t("dock.waitingBeforeStart")}</p>{/if}
  {#if outputGone && sub.lines.length === 0 && (sub.status === "done" || sub.status === "error")}<p class="shrink-0 px-4 py-2 text-xs text-muted" role="status" data-testid="subthread-output-gone">{i18n.t("dock.outputGone")}</p>{/if}
  {#if delivered || status}<p class="shrink-0 px-4 pb-1 text-xs text-muted" role="status">{delivered ? i18n.t("chat.delivered") : status}</p>{/if}
  {#if error}<p class="shrink-0 px-4 pb-1 text-2xs text-danger" role="alert">{error}</p>{/if}
  <form
    class="flex shrink-0 items-center gap-2 border-t border-line bg-surface py-1 pe-1.5 ps-1 transition-colors focus-within:border-t-steer"
    data-testid="subthread-direct-form"
    onsubmit={(e) => {
      e.preventDefault();
      void steer();
    }}
  >
    <input {...plainText}
      class="h-8 min-w-0 flex-1 bg-transparent px-3 text-xs placeholder:text-faint focus:outline-none"
      placeholder={i18n.t("chat.direct", { agent: sub.agent })}
      aria-label={i18n.t("chat.direct", { agent: sub.agent })}
      data-testid="subthread-direct-input"
      bind:value={text}
    />
    <button type="submit" data-testid="subthread-direct-send" aria-label={i18n.t("chat.sendDirect", { agent: sub.agent })} class="flex h-8 shrink-0 items-center gap-1.5 rounded-full bg-steer/15 px-3.5 text-xs font-medium text-steer transition-colors hover:bg-steer/25 disabled:opacity-40" disabled={!text.trim() || sending}><Icon name="send" size={13} />{i18n.t("chat.send")}</button>
  </form>
</div>
