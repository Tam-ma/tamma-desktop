<script lang="ts">
  import { startFailureMessage } from "../../ipc/transport";
  import { i18n } from "../../i18n/i18n.svelte";
  import { decidedRowLabel } from "../../lawh/decided";
  import { lawhAccess } from "../../lawh/access.svelte";
  import DecisionCard from "../lawh/DecisionCard.svelte";
  import { escalationSummary } from "../../lawh/escalation";
  import ReviewThread from "../review/ReviewThread.svelte";
  import Icon from "../primitives/Icon.svelte";
  import ProviderStatusList from "./ProviderStatusList.svelte";
  import MarkdownText from "../primitives/MarkdownText.svelte";
  import type { OrcItem } from "../../ipc/types";
  import { daemon } from "../../stores/daemon.svelte";
  import { flowWaitKey } from "../../workflows/flow-wait";
  import { usage } from "../../stores/usage.svelte";
  import type { WorkflowRunState } from "../../ipc/types";
  import TryAgainButton from "../usage/TryAgainButton.svelte";
  import { codingStatusLines, limitsWaitNow, limitsWaitText, plainDecisionTitle, runApprovalCount, runChipText } from "../../stores/projection";
  import { ui } from "../../stores/ui.svelte";
  import { updates } from "../../stores/updates.svelte";
  import { plainRepairNotice } from "../../workflows/not-done";
  import { formatStatusLabel } from "../../workflows/completion";
  import { formatAttachmentSize } from "../../chat/pasted-attachments";
  import { tammaAi } from "../../brain/brain.svelte";
  import { waitsForBrainRun } from "../../brain/tamma-ai";
  import AgentMessageBubble from "./AgentMessageBubble.svelte";
  import BrainWaitCard from "./BrainWaitCard.svelte";
  import AgentMessageRow from "./AgentMessageRow.svelte";
  import InterventionCard from "./InterventionCard.svelte";
  import PeerMessageRow from "./PeerMessageRow.svelte";
  import QuestionCard from "./QuestionCard.svelte";
  import RunCompletionCard from "./RunCompletionCard.svelte";
  import StartProposalCard from "./StartProposalCard.svelte";
  import BlocksV1Card from "../../workflows/BlocksV1Card.svelte";
  import BlocksV1EndReport from "../../workflows/BlocksV1EndReport.svelte";

  let { item }: { item: OrcItem } = $props();

  const time = (at: number) => new Date(at).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  const liveRun = $derived(item.kind === "activity" && item.runId ? (daemon.state.workflowRuns[item.runId] ?? null) : null);
  const liveStages = $derived(liveRun ? Object.values(liveRun.stages) : []);
  /** Tool approvals the run's turns wait on you for (they win over "coding"). */
  // Approvals wait on you only while the run is live (a stale entry after it ended counts for nothing).
  const liveApprovals = $derived(
    liveRun && (liveRun.status === "running" || liveRun.status === "waiting") ? runApprovalCount(liveRun, daemon.approvals) : 0,
  );
  type LimitsWait = NonNullable<WorkflowRunState["waitingForLimits"]>;
  /** The accounts a run waits on that still exist and can run (removed or off accounts drop). */
  const waitAccounts = (w: LimitsWait) =>
    (w.accountIds ?? []).flatMap((id) => {
      const a = usage.accounts.find((x) => x.id === id && x.checkEnabled !== false && x.status !== "removed");
      return a ? [{ id, label: a.label }] : [];
    });
  /** The wait as it stands now: the accounts' live limits win over what the event said. */
  const liveWait = (w: LimitsWait): LimitsWait => limitsWaitNow(w, usage.accounts);
  /** The open questions of the Tamma AI run this note says is paused: answered here, in the
   *  thread, as well as in Settings. They live in memory only (`brain_run_pending`). */
  const runWaits = $derived(
    item.kind === "message" && item.brainRunId ? waitsForBrainRun(tammaAi.waits, item.brainRunId) : [],
  );
  let now = $state(Date.now());
  $effect(() => {
    if (runWaits.length === 0) return;
    const t = setInterval(() => (now = Date.now()), 1000);
    return () => clearInterval(t);
  });
  let cancelling = $state(false);
  let cancelError = $state("");
  /** Cancels work waiting for a flow (the only thing the person can do with that wait). */
  async function cancelRun() {
    if (!liveRun || cancelling) return;
    cancelling = true;
    cancelError = "";
    try {
      await daemon.call({ op: "workflow_cancel", workflow_id: liveRun.workflowId });
    } catch (cause) {
      cancelError = startFailureMessage(cause, i18n.t("run.flowOff.cancelFailed"));
    } finally {
      cancelling = false;
    }
  }
  let actionText = $state("");
  let openedCheckText = $state<string | null>(null);
  let blocksV1Submitting = $state(false);
  let blocksV1Feedback = $state<string | null>(null);
  let blocksV1DaemonLoaded = $state(false);
  let blocksV1DaemonCard = $state<import("../../workflows/blocks-v1").BlocksV1CardModel | null>(null);
  let blocksV1DaemonLastAnswer = $state<import("../../workflows/blocks-v1").LastAnswerButtonState | null>(null);

  function mapDaemonLastAnswer(
    raw: unknown,
  ): import("../../workflows/blocks-v1").LastAnswerButtonState | null {
    if (!raw || typeof raw !== "object") return null;
    const la = raw as {
      has_last_answer?: boolean;
      run_ended?: boolean;
      ended_from_another_computer?: boolean;
      stop_pressed_while_report_may_be_out?: boolean;
      server_answered_end?: boolean;
      effect?: string;
      last_answer_summary?: string | null;
      last_answer_author?: string | null;
    };
    if (typeof la.has_last_answer !== "boolean") return null;
    const effect =
      la.effect === "end_the_run" ||
      la.effect === "work_on_it_again" ||
      la.effect === "ask_me"
        ? la.effect
        : "default";
    return {
      hasLastAnswer: la.has_last_answer,
      runEnded: Boolean(la.run_ended),
      endedFromAnotherComputer: Boolean(la.ended_from_another_computer),
      stopPressedWhileReportMayBeOut: Boolean(la.stop_pressed_while_report_may_be_out),
      serverAnsweredEnd: Boolean(la.server_answered_end),
      effect,
      ...(typeof la.last_answer_summary === "string" && la.last_answer_summary.length > 0
        ? { lastAnswerSummary: la.last_answer_summary }
        : {}),
      ...(typeof la.last_answer_author === "string" && la.last_answer_author.length > 0
        ? { lastAnswerAuthor: la.last_answer_author }
        : {}),
    };
  }

  function mapDaemonOpenCard(raw: unknown): import("../../workflows/blocks-v1").BlocksV1CardModel | null {
    if (!raw || typeof raw !== "object") return null;
    const c = raw as {
      card_id?: string;
      card_kind?: string;
      question_id?: string;
      step_id?: string;
      work_showable?: boolean;
      offers_tick?: boolean;
      buttons?: { id: string; label?: string; app_word?: string; is_yes: boolean; takes_words?: string }[];
      shown_open_points?: { point_id: string; kind: string; reason?: string; showable?: boolean }[];
      display?: {
        title?: string;
        question?: string;
        status_line?: string;
        more?: string;
        report_may_be_out?: boolean;
        sections?: { heading: string; body: string }[];
        buttons?: { id: string; label: string; is_yes?: boolean; takes_words?: string }[];
        work_items?: { step_id: string; title?: string; content: string; version: number; is_only_a_part?: boolean }[];
        changed_files?: {
          path: string;
          state?: string;
          diff?: string;
          content?: string;
          summary?: string;
          size_bytes?: number;
        }[];
        not_made_steps?: string[];
        open_points?: { point_id: string; kind: string; reason?: string; showable?: boolean }[];
        partial_steps?: string[];
        reason?: string;
      };
    };
    if (typeof c.card_id !== "string") return null;
    const display = c.display ?? {};
    if (c.card_kind === "late_no") {
      const reportOut = Boolean(display.report_may_be_out);
      return {
        cardId: c.card_id,
        kind: "late_no",
        question: reportOut
          ? "The report may already have gone out. What do you want to do?"
          : "Work has already begun. What do you want to do?",
        statusLine:
          typeof display.status_line === "string"
            ? display.status_line
            : reportOut
              ? "The report may already be with the server. Stop it ends the run."
              : "Nothing new will start until you choose.",
        sections: [],
        openPointsUnreadable: false,
        workShowable: true,
        openPoints: [],
        partialSteps: [],
        offersTick: false,
        options: [
          {
            id: "stop_it",
            label: reportOut ? "Stop it — end the run" : "Stop it",
            isYes: false,
            takesWords: "none",
          },
          { id: "let_it_finish", label: "Let it finish", isYes: false, takesWords: "none" },
        ],
      };
    }
    const displayButtonsById = new Map(
      (Array.isArray(display.buttons) ? display.buttons : []).map((b) => [b.id, b]),
    );
    const opts = Array.isArray(c.buttons) && c.buttons.length > 0
      ? c.buttons.map((b) => {
          const disp = displayButtonsById.get(b.id);
          const label =
            (typeof b.label === "string" && b.label.length > 0 && b.label) ||
            (typeof disp?.label === "string" && disp.label.length > 0 && disp.label) ||
            (typeof b.app_word === "string" && b.app_word.length > 0 && b.app_word) ||
            b.id;
          return {
            id: b.id,
            label,
            isYes: Boolean(b.is_yes),
            takesWords: (b.takes_words === "must_be_filled" || b.takes_words === "may_stay_empty"
              ? b.takes_words
              : "none") as "none" | "may_stay_empty" | "must_be_filled",
          };
        })
      : Array.isArray(display.buttons)
        ? display.buttons.map((b) => ({
            id: b.id,
            label: b.label,
            isYes: Boolean(b.is_yes),
            takesWords: (b.takes_words === "must_be_filled" || b.takes_words === "may_stay_empty"
              ? b.takes_words
              : "none") as "none" | "may_stay_empty" | "must_be_filled",
          }))
        : [];
    const displayPointsById = new Map(
      (Array.isArray(display.open_points) ? display.open_points : []).map((p) => [p.point_id, p]),
    );
    const mappedWorkItems: import("../../workflows/blocks-v1").BlocksV1WorkItem[] = [
      ...(Array.isArray(display.work_items)
        ? display.work_items.map((w) => ({
            stepId: w.step_id,
            title: w.title || w.step_id,
            content: w.content,
            version: w.version,
            ...(w.is_only_a_part ? { isOnlyAPart: true } : {}),
          }))
        : []),
      ...(Array.isArray(display.not_made_steps)
        ? display.not_made_steps.map((stepId) => ({
            stepId,
            title: `${stepId} (not made)`,
            content: "Not made yet in this run.",
            version: 0,
          }))
        : []),
    ];
    const mappedChangedFiles: import("../../workflows/blocks-v1").BlocksV1ChangedFile[] =
      Array.isArray(display.changed_files)
        ? display.changed_files
            .filter((f) => typeof f?.path === "string" && f.path.length > 0)
            .map((f) => {
              const state =
                f.state === "new" ||
                f.state === "changed" ||
                f.state === "deleted" ||
                f.state === "binary" ||
                f.state === "earlier_state_unknown"
                  ? f.state
                  : "changed";
              return {
                path: f.path,
                state,
                ...(typeof f.diff === "string" ? { diff: f.diff } : {}),
                ...(typeof f.content === "string" ? { content: f.content } : {}),
                ...(typeof f.summary === "string" ? { summary: f.summary } : {}),
                ...(typeof f.size_bytes === "number" ? { sizeBytes: f.size_bytes } : {}),
              };
            })
        : [];
    return {
      cardId: c.card_id,
      kind: (c.card_kind as import("../../workflows/blocks-v1").BlocksV1CardKind) ?? "flow_question",
      question:
        (typeof display.question === "string" && display.question) ||
        (typeof display.title === "string" && display.title) ||
        c.question_id ||
        "",
      statusLine:
        (typeof display.status_line === "string" && display.status_line) ||
        (typeof display.reason === "string" && display.reason) ||
        "",
      ...(typeof display.more === "string" ? { more: display.more } : {}),
      ...(mappedWorkItems.length > 0 ? { workItems: mappedWorkItems } : {}),
      ...(mappedChangedFiles.length > 0 ? { changedFiles: mappedChangedFiles } : {}),
      sections: Array.isArray(display.sections)
        ? display.sections.map((s) => ({ heading: s.heading, body: s.body, sourceStep: c.step_id ?? "" }))
        : [],
      openPointsUnreadable: false,
      workShowable: c.work_showable !== false,
      openPoints: Array.isArray(c.shown_open_points)
        ? c.shown_open_points.map((p) => {
            const disp = displayPointsById.get(p.point_id);
            return {
              pointId: p.point_id,
              reason:
                (typeof p.reason === "string" && p.reason.length > 0 && p.reason) ||
                (typeof disp?.reason === "string" && disp.reason.length > 0 && disp.reason) ||
                p.kind,
              showable: p.showable !== false && disp?.showable !== false,
            };
          })
        : [],
      partialSteps: Array.isArray(display.partial_steps) ? display.partial_steps : [],
      offersTick: Boolean(c.offers_tick),
      options: opts,
    };
  }

  async function refreshBlocksV1OpenCard(runId: string, clearIfNull = false) {
    try {
      const res = (await daemon.call({
        op: "blocks_v1_open_card",
        run_id: runId,
      })) as { card?: unknown; last_answer?: unknown } | undefined;
      if (res && "last_answer" in res) {
        const mappedLa = mapDaemonLastAnswer(res.last_answer);
        if (mappedLa !== null) {
          blocksV1DaemonLastAnswer = mappedLa;
        }
      }
      if (res && "card" in res) {
        const mapped = mapDaemonOpenCard(res.card);
        if (mapped !== null || clearIfNull) {
          blocksV1DaemonLoaded = true;
          blocksV1DaemonCard = mapped;
        }
      }
    } catch {
      // Keep current card if daemon open-card query is unavailable.
    }
  }

  $effect(() => {
    if (item.kind === "blocks_v1_card") {
      void refreshBlocksV1OpenCard(item.runId);
    }
  });

  async function handleBlocksV1Choose(
    runId: string,
    card: import("../../workflows/blocks-v1").BlocksV1CardModel,
    optionId: string,
    payload: { tickChecked: boolean; words?: string },
  ) {
    if (blocksV1Submitting) return;
    blocksV1Submitting = true;
    blocksV1Feedback = null;
    try {
      const res = (await daemon.call({
        op: "blocks_v1_answer",
        card_id: card.cardId,
        button_id: optionId,
        tick_checked: payload.tickChecked,
        ...(payload.words !== undefined ? { words: payload.words } : {}),
      })) as { status?: string; message?: string; new_card_id?: string };
      if (
        res?.status === "accepted" ||
        res?.status === "action_applied" ||
        res?.status === "action_queued" ||
        res?.status === "void_reask" ||
        res?.status === "already_answered" ||
        res?.status === "unknown_card"
      ) {
        await refreshBlocksV1OpenCard(runId, true);
      }
      if (typeof res?.message === "string" && res.message.length > 0) {
        blocksV1Feedback = res.message;
      } else if (typeof res?.status === "string" && res.status !== "accepted") {
        blocksV1Feedback = res.status;
      }
    } catch (cause) {
      blocksV1Feedback = startFailureMessage(cause, "Could not send answer. Try again.");
    } finally {
      blocksV1Submitting = false;
    }
  }
  async function handleBlocksV1LastAnswer(runId: string) {
    if (blocksV1Submitting) return;
    blocksV1Submitting = true;
    blocksV1Feedback = null;
    try {
      const res = (await daemon.call({
        op: "blocks_v1_late_no",
        run_id: runId,
      })) as { outcome?: string; card_id?: string; report_may_be_out?: boolean };
      if (res?.outcome === "held_for_person_decision" && typeof res.card_id === "string") {
        blocksV1DaemonLoaded = true;
        blocksV1DaemonCard = {
          cardId: res.card_id,
          kind: "late_no",
          question: res.report_may_be_out
            ? "The report may already have gone out. What do you want to do?"
            : "Work has already begun. What do you want to do?",
          statusLine: res.report_may_be_out
            ? "The report may already be with the server. Stop it ends the run."
            : "Nothing new will start until you choose.",
          sections: [],
          openPointsUnreadable: false,
          workShowable: true,
          openPoints: [],
          partialSteps: [],
          offersTick: false,
          options: [
            {
              id: "stop_it",
              label: res.report_may_be_out ? "Stop it — end the run" : "Stop it",
              isYes: false,
              takesWords: "none",
            },
            { id: "let_it_finish", label: "Let it finish", isYes: false, takesWords: "none" },
          ],
        };
      } else if (res?.outcome === "reverted_to_question_with_no") {
        blocksV1Feedback = "Last answer taken back.";
        await refreshBlocksV1OpenCard(runId, true);
      } else if (res?.outcome === "needs_words_for_no") {
        blocksV1Feedback = "Please write your direction for this no.";
        await refreshBlocksV1OpenCard(runId, true);
      } else if (typeof res?.outcome === "string") {
        blocksV1Feedback = res.outcome;
      }
    } catch (cause) {
      blocksV1Feedback = startFailureMessage(cause, "Could not take back last answer. Try again.");
    } finally {
      blocksV1Submitting = false;
    }
  }
  async function handleBlocksV1OpenCheckText(
    runId: string,
    entry: import("../../workflows/blocks-v1").WhoCheckedLink,
  ) {
    const res = (await daemon.call({
      op: "blocks_v1_check_text",
      run_id: runId,
      step_id: entry.checkStepId,
      version: entry.versionShown,
    })) as { found?: boolean; text?: string | null };
    openedCheckText =
      res?.found && typeof res.text === "string"
        ? res.text
        : `${entry.checkStepId} (v${entry.versionShown}) — check text unavailable`;
  }
  let busy = $state(false);
  let openAttachmentId = $state<string | null>(null);
  async function openAction() {
    if (item.kind !== "activity" || !item.runId || busy) return;
    busy = true;
    try {
      const run = await daemon.call({op:"workflow_status", workflow_id:item.runId}) as {status:string; stages:{stage_id:string;state:string}[]; waiting_on?: unknown; coding?: unknown};
      actionText = [formatStatusLabel(run.status), ...codingStatusLines(run), ...run.stages.map(s => s.stage_id + " · " + formatStatusLabel(s.state))].join("\n");
    } catch (cause) {
      actionText = startFailureMessage(cause, "Could not confirm the result. Try again.");
    }
    finally { busy = false; }
  }
</script>

{#if item.kind === "review"}
  <div class="thread-col py-1"><ReviewThread workflowId={item.workflowId} kind={item.reviewKind} version={item.version} /></div>
{:else if item.kind === "completion"}
  <div class="thread-col py-1.5"><RunCompletionCard completion={item} /></div>
{:else if item.kind === "activity" && item.proposalId}
  <!-- A start waiting on you is a card, not a passing note. -->
  <div class="thread-col py-1.5"><StartProposalCard {item} proposalId={item.proposalId} /></div>
{:else if item.kind === "activity"}
  <div class="thread-col py-1 text-xs text-muted">
    {item.label}
    {#if item.details.length}<p class="whitespace-pre-wrap" data-testid="orc-proposal-details">{item.details.join("\n")}</p>{/if}
    {#if liveRun}
      <div class="mt-1 flex flex-wrap items-center gap-1.5" data-testid="activity-run-stages">
        <span
          class="chip !h-5 text-2xs {liveRun.status === 'escalated' || liveApprovals > 0 ? 'border-warn/40 bg-warn/10 text-warn' : ''}"
          data-testid="activity-run-state"
          data-status={liveRun.status}
          data-waiting-on={liveApprovals > 0
            ? "person"
            : liveRun.status === "waiting" && liveRun.codingWait
              ? "coding"
              : liveRun.status === "waiting" && liveRun.codingStalled
                ? "stalled"
                : undefined}
        >
          {runChipText(liveRun, liveApprovals)}
        </span>
        {#each liveStages as st (st.stageId)}
          <span class="chip !h-5 text-2xs">{st.title} · {formatStatusLabel(st.status)}</span>
        {/each}
        {#if (liveRun.status === "running" || liveRun.status === "waiting") && !(liveRun.status === "waiting" && liveRun.waitingForFlow)}
          <button
            type="button"
            class="btn btn-sm !h-5 px-2 text-2xs"
            disabled={cancelling}
            onclick={cancelRun}
            data-testid="activity-run-stop"
          >
            {i18n.t("run.flowOff.cancel")}
          </button>
        {/if}
      </div>
      {#if cancelError && !(liveRun.status === "waiting" && liveRun.waitingForFlow)}
        <p class="mt-1 text-xs text-danger" role="alert">{cancelError}</p>
      {/if}
      {#if liveRun.status === "waiting" && liveRun.waitingForLimits}
        <p class="mt-1.5 rounded-md border border-warn/40 bg-warn/10 px-2.5 py-1.5 text-xs text-warn" role="status" data-testid="run-waiting-limits">
          {limitsWaitText(liveWait(liveRun.waitingForLimits))}
          {#each waitAccounts(liveRun.waitingForLimits) as a (a.id)}
            <span class="ms-1"><TryAgainButton id={a.id} label={a.label} /></span>
          {/each}
        </p>
      {/if}
      {#if liveRun.status === "waiting" && liveRun.waitingForFlow}
        <p class="mt-1.5 rounded-md border border-warn/40 bg-warn/10 px-2.5 py-1.5 text-xs text-warn" role="status" data-testid="run-waiting-flow">
          {i18n.t(flowWaitKey(liveRun.waitingForFlow))}
          <button class="btn btn-sm ms-1" disabled={cancelling} onclick={cancelRun} data-testid="run-waiting-flow-cancel">{i18n.t("run.flowOff.cancel")}</button>
        </p>
        {#if cancelError}<p class="mt-1 text-xs text-danger" role="alert">{cancelError}</p>{/if}
      {/if}
      {#if liveRun.status === "escalated" && liveRun.source === "tamma_ai"}
        <p class="mt-1.5 rounded-md border border-warn/40 bg-warn/10 px-2.5 py-1.5 text-xs text-warn" role="status" data-testid="tamma-ai-escalated-notice">
          {i18n.t("tammaAi.run.escalatedNotice")}
        </p>
      {/if}
    {/if}
    {#if item.runId}<button class="btn btn-sm" disabled={busy} onclick={openAction} data-testid="orc-row-action">{i18n.t("activity.viewRequest")}</button>{/if}
    {#if actionText}<p class="whitespace-pre-wrap">{actionText}</p>{/if}
  </div>
{:else if item.kind === "divider"}
  <div class="thread-col flex items-center gap-3 pt-5 pb-3 text-xs text-faint" role="separator" data-task-id={item.taskId}>
    <span class="h-px flex-1 bg-line"></span>
    <span>{item.label} · {time(item.at)}</span>
    <span class="h-px flex-1 bg-line"></span>
  </div>
{:else if item.kind === "message" && item.senderKind === "agent"}
  <div class="thread-col py-1.5"><div class="thread-measure"><AgentMessageBubble message={item} /></div></div>
{:else if item.kind === "message" && item.role === "user" && item.replyToAskId}
  <!-- Answer is rendered inside its paired QuestionCard so Q&A stays on one card. -->
{:else if item.kind === "message" && item.role === "user"}
  <!-- Your message: a soft bubble on the end edge (visual system §5.2). -->
  <article class="group thread-col flex flex-col items-end pt-2" aria-label="{item.author} message" data-role={item.role}>
    {#if item.attachments && item.attachments.length > 0}
      {@const opened = openAttachmentId ? (item.attachments.find((a) => a.id === openAttachmentId) ?? null) : null}
      <div class="mb-1.5 flex max-w-[min(85%,var(--thread-max-width))] flex-wrap justify-end gap-1.5" data-testid="user-message-attachments">
        {#each item.attachments as att (att.id)}
          {@const isOpen = openAttachmentId === att.id}
          {@const hasPreview = Boolean(att.content || att.preview)}
          <button
            type="button"
            class="inline-flex max-w-full items-center gap-1.5 rounded-control border px-2.5 py-1 text-2xs transition-colors {isOpen ? 'border-accent bg-accent/15 text-fg' : 'border-line bg-surface text-fg hover:bg-hover'}"
            aria-expanded={hasPreview ? isOpen : undefined}
            aria-label={i18n.t(isOpen ? "chat.attachment.hidePreview" : "chat.attachment.preview", { name: att.name })}
            disabled={!hasPreview}
            onclick={() => (openAttachmentId = isOpen ? null : att.id)}
            data-testid="user-message-attachment-chip"
            data-attachment={att.name}
          >
            <Icon name="paperclip" size={12} class="shrink-0 text-faint" />
            <span class="truncate font-mono font-medium">{att.name}</span>
            <span class="shrink-0 text-faint">· {i18n.t("chat.attachment.lines", { count: att.lineCount })} · {formatAttachmentSize(att.sizeBytes)}</span>
          </button>
        {/each}
      </div>
      {#if opened && (opened.content || opened.preview)}
        <pre
          class="mb-1.5 max-h-56 w-full max-w-[min(85%,var(--thread-max-width))] overflow-auto rounded-control border border-line bg-surface px-3 py-2 font-mono text-2xs leading-relaxed whitespace-pre-wrap text-muted"
          data-testid="user-message-attachment-preview"
        >{opened.content ?? opened.preview}</pre>
      {/if}
    {/if}
    {#if item.text.trim().length > 0}
      <p class="max-w-[min(85%,var(--thread-max-width))] rounded-bubble bg-bubble px-4 py-2.5 text-prose break-words whitespace-pre-wrap">{item.text}</p>
    {/if}
    <span class="mt-0.5 px-1 text-2xs text-faint opacity-0 transition-opacity duration-150 group-hover:opacity-100">{time(item.at)}</span>
  </article>
{:else if item.kind === "message" && item.role === "orc" && item.asks && !item.failure}
  <div class="thread-col py-1.5"><div class="thread-measure"><QuestionCard message={item} /></div></div>
{:else if item.kind === "message"}
  <!-- The reply: plain prose, no bubble and no author gutter. -->
  <article class="group thread-col pt-2" aria-label="{item.author === "orc" ? i18n.t("chat.assistant") : item.author} message" data-role={item.role}>
    {#if item.failure && item.accounts && item.accounts.length > 0}
      <!-- No account could answer: every account per provider, why, and when it resets. -->
      <ProviderStatusList accounts={item.accounts} hint={item.accountsHint ?? null} />
    {:else if item.failure === "quota_exhausted"}
      <!-- Out of usage with no other account left: the real reason and reset time. The chat
           moves to another ranked account on its own when one has usage, so nothing is offered. -->
      <p class="thread-measure text-prose break-words whitespace-pre-wrap text-warn" data-testid="quota-reason">{item.text}</p>
    {:else if item.failure}
      <p class="thread-measure text-prose break-words whitespace-pre-wrap text-muted">{i18n.t(item.failure === "provider_turn.no_ready_provider" ? "chat.noProvider" : item.failure === "weaker_model_only" ? "chat.weakerModelOnly" : item.failure === "context_too_small" ? "chat.contextTooSmall" : item.failure === "cancelled" ? "chat.stopped" : "chat.unavailable")}{#if item.streaming}<span class="ml-0.5 inline-block h-4 w-0.5 animate-pulse rounded-full bg-accent align-middle"></span>{/if}</p>
    {:else}
      <MarkdownText class="thread-measure" text={item.repairNotice ? plainRepairNotice(item.text) : item.text} streaming={item.streaming} />
      {#if item.updateRequired}
        <div class="thread-measure mt-2">
          <button type="button" class="btn btn-sm btn-primary" data-testid="thread-update-button" onclick={() => { ui.showSettings("updates"); void updates.check(); }}>{i18n.t("tammaAi.guide.updateButton")}</button>
        </div>
      {/if}
    {/if}
    {#each runWaits as wait (wait.runId + "/" + wait.waitId)}
      <div class="thread-measure" data-testid="thread-brain-wait">
        <BrainWaitCard
          {wait}
          {now}
          onRespond={(choice, answer) => tammaAi.respond(wait, choice, answer)}
          onStop={() => tammaAi.cancelRun(wait.runId)}
        />
      </div>
    {/each}
    <span class="mt-0.5 block text-2xs text-faint opacity-0 transition-opacity duration-150 group-hover:opacity-100">{time(item.at)}</span>
  </article>
{:else if item.kind === "agent_sent" || item.kind === "agent_wait"}
  <div class="thread-col py-1"><div class="thread-measure"><AgentMessageRow {item} /></div></div>
{:else if item.kind === "peer_message"}
  <div class="thread-col py-1.5"><div class="thread-measure"><PeerMessageRow {item} /></div></div>
{:else if item.kind === "intervention"}
  <div class="thread-col py-0.5"><InterventionCard card={item} /></div>
{:else if item.kind === "blocks_v1_card"}
  {@const activeBlocksV1Card = blocksV1DaemonLoaded ? blocksV1DaemonCard : item.card}
  {@const activeLastAnswerState = blocksV1DaemonLastAnswer ?? item.lastAnswerState}
  {#if activeBlocksV1Card}
    <div class="thread-col py-1.5" data-testid="orc-row-blocks-v1-card">
      <BlocksV1Card
        card={activeBlocksV1Card}
        {...(activeBlocksV1Card.kind !== "late_no" && activeLastAnswerState ? { lastAnswerState: activeLastAnswerState } : {})}
        submitting={blocksV1Submitting}
        feedbackMessage={blocksV1Feedback}
        onChoose={(optionId, payload) => {
          if (item.kind === "blocks_v1_card") {
            void handleBlocksV1Choose(item.runId, activeBlocksV1Card, optionId, payload);
          }
        }}
        onLastAnswerAction={() => {
          if (item.kind === "blocks_v1_card") {
            void handleBlocksV1LastAnswer(item.runId);
          }
        }}
      />
    </div>
  {:else if blocksV1Feedback}
    <p class="thread-col py-1 text-xs text-muted" role="status" data-testid="blocks-v1-action-feedback">
      {blocksV1Feedback}
    </p>
  {/if}
{:else if item.kind === "blocks_v1_end_report"}
  <div class="thread-col py-1.5" data-testid="orc-row-blocks-v1-end-report">
    <BlocksV1EndReport
      report={item.report}
      onOpenCheckText={(entry) => {
        if (item.kind === "blocks_v1_end_report") {
          void handleBlocksV1OpenCheckText(item.runId, entry);
        }
      }}
    />
    {#if openedCheckText}
      <p class="mt-2 text-xs text-muted" data-testid="orc-row-blocks-v1-check-text">{openedCheckText}</p>
    {/if}
  </div>
{:else if item.kind === "decision"}
  {@const decision = daemon.state.decisions.find(d => item.kind === "decision" && d.id === item.decisionId)}
  {@const decided = decision ? decidedRowLabel(decision) : null}
  {#if !lawhAccess.on}
    <!-- Signed out there is no Lawh: the decision is answered right here (task.respond resumes the gate). -->
    {#if decision}
      <div class="thread-col py-1.5" data-testid="orc-row-inline-decision"><DecisionCard {decision} compact /></div>
    {:else}
      <!-- Not loaded yet: no button (there is no Decisions pane to open while signed out). -->
      <div class="thread-col py-1.5" data-testid="orc-row-inline-loading">
        <div class="flex items-center gap-3 rounded-card border border-line bg-surface px-3.5 py-2.5 text-[13px]">
          <Icon name={item.severity === "always_escalate" ? "alert" : "flag"} size={15} class="shrink-0 {item.severity === 'always_escalate' ? 'text-danger' : 'text-warn'}" />
          <div class="min-w-0 flex-1">
            {plainDecisionTitle(item.title, undefined)}
            <p class="mt-1 text-xs text-muted" role="status">{i18n.t("decision.planLoading")}</p>
          </div>
        </div>
      </div>
    {/if}
  {:else}
  <div class="thread-col py-1.5">
    <div class="flex items-center gap-3 rounded-card border border-line bg-surface px-3.5 py-2.5 text-[13px]">
      <Icon name={item.severity === "always_escalate" ? "alert" : "flag"} size={15} class="shrink-0 {item.severity === 'always_escalate' ? 'text-danger' : 'text-warn'}" />
      <div class="min-w-0 flex-1">
        {plainDecisionTitle(decision?.escalation ? decision.title : item.title, decision)}
        {#if decision?.escalation}
          {@const summary = escalationSummary(decision.summary, decision.escalation)}
          {#if summary}<p class="mt-1 line-clamp-3 whitespace-pre-wrap text-xs text-muted">{summary}</p>{/if}
        {/if}
        {#if decision?.workflowId && (decision.documentType === "plan" || decision.documentType === "review")}
          {@const kind = decision.documentType === "plan" ? "plan" : "diff"}
          <ReviewThread workflowId={decision.workflowId} {kind}
            version={daemon.reviewVersion(decision.projectId, decision.workflowId, kind)}
            documentId={decision.documentId} />
        {/if}
      </div>
      {#if decided}<span class="chip shrink-0 border-ok/40 bg-ok/10 text-ok" data-testid="orc-row-decided"><Icon name="lock" size={11} />{decided}</span>{/if}
      <button type="button" class="btn btn-sm shrink-0" onclick={() => ui.openDecision(item.decisionId)} data-testid="orc-row-review"><Icon name={decided ? "arrowRight" : "vote"} size={13} />{decided ? i18n.t("decision.openDecided") : i18n.t("decision.reviewAndDecide")}</button>
    </div>
  </div>
  {/if}
{/if}
