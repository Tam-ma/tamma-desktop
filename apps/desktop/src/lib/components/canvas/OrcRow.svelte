<script lang="ts">
  import { startFailureMessage } from "../../ipc/transport";
  import { i18n } from "../../i18n/i18n.svelte";
  import { decidedRowLabel } from "../../lawh/decided";
  import { escalationSummary } from "../../lawh/escalation";
  import ReviewThread from "../review/ReviewThread.svelte";
  import Icon from "../primitives/Icon.svelte";
  import MarkdownText from "../primitives/MarkdownText.svelte";
  import type { OrcItem } from "../../ipc/types";
  import { daemon } from "../../stores/daemon.svelte";
  import { usage } from "../../stores/usage.svelte";
  import type { WorkflowRunState } from "../../ipc/types";
  import TryAgainButton from "../usage/TryAgainButton.svelte";
  import { obj, s } from "../../ipc/daemon-ops";
  import { codingStatusLines, formatStartProposalDetails, limitsWaitNow, limitsWaitText, plainDecisionTitle, runApprovalCount, runChipText } from "../../stores/projection";
  import { rolesPrompt } from "../../stores/rolesPrompt.svelte";
  import { ui } from "../../stores/ui.svelte";
  import { formatStatusLabel } from "../../workflows/completion";
  import AgentMessageBubble from "./AgentMessageBubble.svelte";
  import AgentMessageRow from "./AgentMessageRow.svelte";
  import InterventionCard from "./InterventionCard.svelte";
  import PeerMessageRow from "./PeerMessageRow.svelte";
  import QuotaSwitchOffer from "./QuotaSwitchOffer.svelte";
  import RunCompletionCard from "./RunCompletionCard.svelte";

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
  let actionText = $state("");
  let busy = $state(false);
  async function openAction() {
    if (item.kind !== "activity" || busy) return;
    busy = true;
    try {
      if (item.proposalId) {
        if (!canApproveProposal) return;
        // The first run asks who does each kind of work instead of silently using one account.
        if (await rolesPrompt.ensure(item.projectId)) await daemon.call({op:"orc_approve_start",project_id:item.projectId,proposal_id:item.proposalId});
      }
      else if (item.runId) {
        const run = await daemon.call({op:"workflow_status", workflow_id:item.runId}) as {status:string; stages:{stage_id:string;state:string}[]; waiting_on?: unknown; coding?: unknown};
        actionText = [formatStatusLabel(run.status), ...codingStatusLines(run), ...run.stages.map(s => s.stage_id + " · " + formatStatusLabel(s.state))].join("\n");
      }
    } catch (cause) {
      if (!rolesPrompt.handle(cause, item.kind === "activity" ? item.projectId : undefined)) actionText = startFailureMessage(cause, "Could not confirm the result. Try again.");
    }
    finally { busy = false; }
  }

  let proposalDetails = $state<string[] | null>(null);
  let proposalStatus = $state<"idle" | "loading" | "loaded" | "error">("idle");
  let proposalState = $state<string | null>(null);
  let proposalError = $state("");
  let proposalRetry = $state(0);
  let proposalFetchSeq = 0;
  const canApproveProposal = $derived(
    item.kind === "activity" && Boolean(item.proposalId) && proposalStatus === "loaded" && proposalState === "recorded",
  );
  const shownDetails = $derived(item.kind === "activity" ? (proposalDetails ?? item.details) : []);
  $effect(() => {
    void proposalRetry;
    if (item.kind !== "activity" || !item.proposalId) {
      proposalFetchSeq += 1;
      proposalStatus = "idle";
      proposalState = null;
      proposalDetails = null;
      proposalError = "";
      return;
    }
    const projectId = item.projectId;
    const proposalId = item.proposalId;
    const seq = ++proposalFetchSeq;
    proposalStatus = "loading";
    proposalState = null;
    proposalDetails = null;
    proposalError = "";
    void daemon.call({ op: "orc_start_proposal", project_id: projectId, proposal_id: proposalId }).then(
      (raw) => {
        if (
          seq !== proposalFetchSeq
          || item.kind !== "activity"
          || item.proposalId !== proposalId
          || item.projectId !== projectId
        ) return;
        const p = obj(raw);
        const state = s(p["state"]);
        if (s(p["proposal_id"]) !== proposalId || s(p["project_id"]) !== projectId || !state) {
          proposalStatus = "error";
          proposalState = null;
          proposalError = "Could not load proposal details.";
          return;
        }
        const details = formatStartProposalDetails(raw);
        proposalDetails = details.length ? details : null;
        proposalState = state;
        proposalStatus = "loaded";
        const repoPath = s(p["repo_path"]);
        if (repoPath) {
          const project = daemon.state.projects.find((proj) => proj.id === projectId);
          if (project && !project.repoPath) project.repoPath = repoPath;
        }
      },
      (cause: unknown) => {
        if (
          seq !== proposalFetchSeq
          || item.kind !== "activity"
          || item.proposalId !== proposalId
          || item.projectId !== projectId
        ) return;
        proposalStatus = "error";
        proposalState = null;
        proposalDetails = null;
        proposalError = startFailureMessage(cause, "Could not load proposal details.");
      },
    );
  });
</script>

{#if item.kind === "review"}
  <div class="thread-col py-1"><ReviewThread workflowId={item.workflowId} kind={item.reviewKind} version={item.version} /></div>
{:else if item.kind === "completion"}
  <div class="thread-col py-1.5"><RunCompletionCard completion={item} /></div>
{:else if item.kind === "activity"}
  <!-- A start waiting on you is a card, not a passing note. -->
  <div class="thread-col py-1 text-xs {item.proposalId ? 'my-1.5 rounded-lg border border-warn/50 bg-surface-2 px-3 py-2 text-fg' : 'text-muted'}" data-testid={item.proposalId ? "orc-start-proposal" : undefined}>
    {item.label}
    {#if shownDetails.length}<p class="whitespace-pre-wrap" data-testid="orc-proposal-details">{shownDetails.join("\n")}</p>{/if}
    {#if item.proposalId && proposalStatus === "loading"}<p class="text-2xs text-faint" data-testid="orc-proposal-loading">Loading proposal details…</p>{/if}
    {#if item.proposalId && proposalStatus === "error"}
      <div class="mt-1 flex items-center gap-2" role="alert" data-testid="orc-proposal-error">
        <span class="text-danger">{proposalError}</span>
        <button type="button" class="btn btn-sm" onclick={() => { proposalRetry += 1; }} data-testid="orc-proposal-retry">Retry</button>
      </div>
    {/if}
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
      </div>
      {#if liveRun.status === "waiting" && liveRun.waitingForLimits}
        <p class="mt-1.5 rounded-md border border-warn/40 bg-warn/10 px-2.5 py-1.5 text-xs text-warn" role="status" data-testid="run-waiting-limits">
          {limitsWaitText(liveWait(liveRun.waitingForLimits))}
          {#each waitAccounts(liveRun.waitingForLimits) as a (a.id)}
            <span class="ms-1"><TryAgainButton id={a.id} label={a.label} /></span>
          {/each}
        </p>
      {/if}
      {#if liveRun.status === "escalated" && liveRun.source === "tamma_ai"}
        <p class="mt-1.5 rounded-md border border-warn/40 bg-warn/10 px-2.5 py-1.5 text-xs text-warn" role="status" data-testid="tamma-ai-escalated-notice">
          {i18n.t("tammaAi.run.escalatedNotice")}
        </p>
      {/if}
    {/if}
    {#if item.proposalId || item.runId}<button class="btn btn-sm" disabled={busy || (Boolean(item.proposalId) && !canApproveProposal)} onclick={openAction} data-testid="orc-row-action">{item.proposalId ? "Approve and start" : i18n.t("activity.viewRequest")}</button>{/if}
    {#if actionText}<p class="whitespace-pre-wrap">{actionText}</p>{/if}
  </div>
{:else if item.kind === "divider"}
  <div class="thread-col flex items-center gap-3 pt-5 pb-3 text-xs text-faint" role="separator" data-task-id={item.taskId}>
    <span class="h-px flex-1 bg-line"></span>
    <span>{item.label} · {time(item.at)}</span>
    <span class="h-px flex-1 bg-line"></span>
  </div>
{:else if item.kind === "message" && item.senderKind === "agent"}
  <div class="thread-col py-1.5"><AgentMessageBubble message={item} /></div>
{:else if item.kind === "message" && item.role === "user"}
  <!-- Your message: a soft bubble on the end edge (visual system §5.2). -->
  <article class="group thread-col flex flex-col items-end pt-2" aria-label="{item.author} message" data-role={item.role}>
    <p class="max-w-[85%] rounded-bubble bg-bubble px-4 py-2.5 text-prose break-words whitespace-pre-wrap">{item.text}</p>
    <span class="mt-0.5 px-1 text-2xs text-faint opacity-0 transition-opacity duration-150 group-hover:opacity-100">{time(item.at)}</span>
  </article>
{:else if item.kind === "message"}
  <!-- The reply: plain prose, no bubble and no author gutter. -->
  <article class="group thread-col pt-2" aria-label="{item.author === "orc" ? i18n.t("chat.assistant") : item.author} message" data-role={item.role}>
    {#if item.failure === "quota_exhausted"}
      <!-- Out of usage: the real reason and reset time, and the offered account. -->
      <p class="text-prose break-words whitespace-pre-wrap text-warn" data-testid="quota-reason">{item.text}</p>
      {#if item.quota}<QuotaSwitchOffer offer={item.quota} />{/if}
    {:else if item.failure}
      <p class="text-prose break-words whitespace-pre-wrap text-muted">{i18n.t(item.failure === "provider_turn.no_ready_provider" ? "chat.noProvider" : item.failure === "cancelled" ? "chat.stopped" : "chat.unavailable")}{#if item.streaming}<span class="ml-0.5 inline-block h-4 w-0.5 animate-pulse rounded-full bg-accent align-middle"></span>{/if}</p>
    {:else}
      <MarkdownText text={item.text} streaming={item.streaming} />
    {/if}
    <span class="mt-0.5 block text-2xs text-faint opacity-0 transition-opacity duration-150 group-hover:opacity-100">{time(item.at)}</span>
  </article>
{:else if item.kind === "agent_sent" || item.kind === "agent_wait"}
  <div class="thread-col py-1"><AgentMessageRow {item} /></div>
{:else if item.kind === "peer_message"}
  <div class="thread-col py-1.5"><PeerMessageRow {item} /></div>
{:else if item.kind === "intervention"}
  <div class="thread-col"><InterventionCard card={item} /></div>
{:else if item.kind === "decision"}
  {@const decision = daemon.state.decisions.find(d => item.kind === "decision" && d.id === item.decisionId)}
  {@const decided = decision ? decidedRowLabel(decision) : null}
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
          <ReviewThread workflowId={decision.workflowId} kind={decision.documentType === "plan" ? "plan" : "diff"} documentId={decision.documentId} />
        {/if}
      </div>
      {#if decided}<span class="chip shrink-0 border-ok/40 bg-ok/10 text-ok" data-testid="orc-row-decided"><Icon name="lock" size={11} />{decided}</span>{/if}
      <button type="button" class="btn btn-sm shrink-0" onclick={() => ui.openDecision(item.decisionId)} data-testid="orc-row-review"><Icon name={decided ? "arrowRight" : "vote"} size={13} />{decided ? i18n.t("decision.openDecided") : i18n.t("decision.reviewAndDecide")}</button>
    </div>
  </div>
{/if}
