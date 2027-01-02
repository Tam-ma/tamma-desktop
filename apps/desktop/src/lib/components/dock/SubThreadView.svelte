<script lang="ts">
  import { tick } from "svelte";
  import { devruns } from "../../devruns/devruns.svelte";
  import { codingStepLabel } from "../../stores/projection";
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
  import { ui } from "../../stores/ui.svelte";
  import { updates } from "../../stores/updates.svelte";
  import { guidanceFor } from "../../brain/tamma-ai";
  import { dockStatusLabel, isLeadAllDone, plainDockErrorReason } from "../../workflows/completion";
  import VirtualStream from "../primitives/VirtualStream.svelte";
  import ThreadBlockedInstallNotice from "./ThreadBlockedInstallNotice.svelte";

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
  // A refreshed snapshot can replace sub without changing the turn we are following.
  const id = $derived(sub.id);
  const project = $derived(sub.projectId);
  const finished = $derived(sub.status === "done" || sub.status === "error");
  const running = $derived(sub.status === "running" && !reviewKind);
  const delegated = $derived.by(() => {
    const run = sub.workflowId ? daemon.state.workflowRuns[sub.workflowId] : null;
    if (finished || !run || run.projectId !== project || run.status !== "waiting" ||
        !run.currentStageId || id !== `${run.workflowId}:${run.currentStageId}`) return null;
    return run.codingWait ?? run.codingAsks ?? run.codingStalled;
  });
  // Coding and debug turns belong to the stage waiting on them, not a separate dock tab.
  const owner = $derived(delegated && (delegated.kind === "coding" || delegated.kind === "debug")
    ? `${sub.workflowId}:${delegated.kind}` : id);
  const attemptStart = $derived.by(() => {
    const kind = delegated?.kind;
    if (!sub.workflowId || (kind !== "coding" && kind !== "debug")) return null;
    const attempts = daemon.state.workflowRuns[sub.workflowId]?.delegatedAttempts;
    const attempt = attempts?.[kind] ?? attempts?.coding;
    if (attempt?.startedAt !== undefined) return attempt.startedAt;
    if (!attempt?.runId) return null;
    // The start event may predate the replay window. Only use a real start
    // from the matching run, otherwise follow the newest owned turn.
    const run = devruns.runs.find((r) => r.runId === attempt.runId && r.projectId === project &&
      r.workWorkflowId === sub.workflowId);
    return run && run.startedAtMs > 0 ? run.startedAtMs : null;
  });
  const step = $derived(delegated && codingStepLabel(delegated.kind, delegated.step));
  let tool = $state("");
  let liveText = $state("");
  const output = $derived(readableOutput(liveText, true));
  const silent = $derived(running && !tool && !output.trim());
  let seconds = $state(0);
  $effect(() => {
    void id;
    void project;
    void attemptStart;
    if (!silent) return;
    const started = Date.now();
    seconds = 0;
    const timer = setInterval(() => { seconds = Math.floor((Date.now() - started) / 1000); }, 1000);
    return () => clearInterval(timer);
  });

  let stream = $state<HTMLPreElement>();
  $effect.pre(() => {
    void output;
    const el = stream;
    if (el && el.scrollHeight - el.clientHeight - el.scrollTop < 4) {
      void tick().then(() => { el.scrollTop = el.scrollHeight; });
    }
  });

  let outputGone = $state(false);
  $effect(() => {
    const thread = owner;
    const since = attemptStart;
    const projectId = project;
    const done = finished;
    const tools = new Map<string, string>();
    tool = "";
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
      const latest = Array.isArray(turns) ? turns.map(obj).filter((t) =>
        t["sub_thread_id"] === thread && t["project_id"] === projectId &&
        (since === null || (typeof t["started_at_ms"] === "number" && t["started_at_ms"] >= since)),
      ).at(-1) : undefined;
      if (!latest || typeof latest["turn_id"] !== "string") {
        // Only mark output unavailable once the sub-agent has actually finished without output;
        // a sub-agent waiting on the user before starting its first turn has not lost any output.
        tools.clear();
        tool = "";
        outputGone = done && !output.trim();
        return !done;
      }
      if (turn !== latest["turn_id"]) {
        turn = latest["turn_id"];
        cursor = 0;
        drained = false;
        tools.clear();
        tool = "";
        liveText = "";
      }
      // A finished turn never changes once read to its end: only re-list, to notice a new turn.
      if (!drained) {
        const page = normalizeTurnPage(await daemon.call({ op: "provider_turn_events", turn_id: turn, after_seq: cursor, limit: 200 }));
        if (stopped) return false;
        if (page.gap) tools.clear();
        for (const event of page.events) {
          if (event.type === "tool_call_started" && event.toolName) tools.set(event.callId ?? "", event.toolName);
          if (event.type === "tool_call_completed") tools.delete(event.callId ?? "");
        }
        tool = page.status === "running" ? Array.from(tools.values()).at(-1) ?? "" : "";
        liveText = (liveText + page.events.map((e) => e.text ?? "").join("")).slice(-65536);
        cursor = page.nextAfterSeq;
        drained = page.status !== "running" && !page.hasMore;
      }
      outputGone = drained && !output.trim();
      return !(done && drained);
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
  {#if !sub.workflowId}
    <ThreadBlockedInstallNotice threadId={sub.id} projectId={sub.projectId} />
  {/if}
  {#if sub.failure}
    {@const needsUpdate = guidanceFor(sub.failure.code) === "updateRequired"}
    <div class="px-4 py-2 text-xs" role="alert">
      <p>{needsUpdate ? i18n.t("tammaAi.guide.updateRequired") : sub.failure.message}</p>
      {#if needsUpdate}
        <button type="button" class="btn btn-sm btn-primary mt-2" data-testid="subthread-update-button" onclick={() => { ui.showSettings("updates"); void updates.check(); }}>{i18n.t("tammaAi.guide.updateButton")}</button>
      {/if}
      <details><summary aria-label="Details" data-testid="subthread-failure-details">Details</summary><code>{sub.failure.code}</code><pre class="whitespace-pre-wrap">{JSON.stringify(sub.failure.details, null, 2)}</pre></details>
    </div>
  {/if}
  {#snippet reviewHeader()}
    {#if reviewWorkflow && reviewKind}
      <div class="[&>details]:my-0 [&>details]:py-1 [&_section]:mt-1 [&_section]:pt-1">
        <ReviewThread workflowId={reviewWorkflow} kind={reviewKind} version={reviewVersion} expanded />
      </div>
    {/if}
  {/snippet}
  <VirtualStream items={sub.lines} header={reviewKind ? reviewHeader : undefined} followTail={!reviewKind} label="@{sub.agent} sub-thread output" class="flex-1 px-4 py-1" estimateSize={22}>
    {#snippet row(line)}
      <p class="whitespace-pre-wrap py-0.5 text-xs leading-5 {whoTone[line.who]}">{line.who === "user" ? "you → " : ""}{reviewKind && line.who !== "user" ? reviewProse(line.text) : line.who === "agent" ? readableOutput(line.text) : line.text}</p>
    {/snippet}
  </VirtualStream>
  {#if running && (step || tool || silent)}
    <p class="shrink-0 truncate px-4 py-1 text-xs text-muted">
      {#if step}{step}{/if}{#if step && (tool || silent)} · {/if}
      {#if tool}
        {i18n.t("dock.usingTool", { tool })}
      {:else if silent}
        {i18n.t("dock.waitingOutput")} · <span class="tabular-nums">{Math.floor(seconds / 60)}:{String(seconds % 60).padStart(2, "0")}</span>
      {/if}
    </p>
  {/if}
  {#if output.trim() && !reviewKind}<pre bind:this={stream} class="min-h-0 max-h-48 overflow-auto whitespace-pre-wrap px-4 text-xs">{output}</pre>{/if}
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
