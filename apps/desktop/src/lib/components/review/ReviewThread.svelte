<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import type { ReviewKind } from "../../ipc/types";
  import { humanizePlanText } from "../../lawh/document-view";
  import { formatReviewerLabel } from "../../review/format";
  import { daemon } from "../../stores/daemon.svelte";

  interface Issue { id: string; severity: string; description: string; proposedAction?: string }
  interface Reviewer { provider?: string; account?: string; verdict: string; summary: string; issues: Issue[] }
  interface Round {
    kind: ReviewKind; document_id: string; subject_id: string; verdict: string; summary: string; issues: Issue[];
    reviewers: Reviewer[]; responses: { issueId: string; response: string }[] | null; changes: string[];
    settled?: "accept"; settled_by?: string; settled_reason?: string;
  }
  let { workflowId, kind, version = "", documentId, expanded = false }: {
    workflowId: string; kind: ReviewKind; version?: string; documentId?: string | null | undefined; expanded?: boolean
  } = $props();
  let rounds = $state<Round[]>([]);
  let stepTitles = $state<Record<string, string>>({});
  let failed = $state(false);
  let retry = $state(0);

  // The virtual stream can supply a fresh row object on every update. Track the
  // scalar inputs so an unchanged review doesn't restart its request.
  const reviewWorkflow = $derived(workflowId);
  const reviewKind = $derived(kind);
  const reviewDocument = $derived(documentId);
  const reviewVersion = $derived(version);

  let open = $derived.by(() => {
    void reviewWorkflow;
    void reviewKind;
    void reviewDocument;
    return expanded;
  });

  // Keep the same review mounted during a refresh (including an open disclosure).
  // Only a different subject should drop the previous history before the read.
  $effect(() => {
    void reviewWorkflow;
    void reviewKind;
    void reviewDocument;
    rounds = [];
    stepTitles = {};
  });

  $effect(() => {
    const id = reviewWorkflow;
    const scope = reviewKind;
    const subject = reviewDocument;
    void reviewVersion;
    void retry;
    let active = true;
    failed = false;
    daemon.call({ op: "workflow_status", workflow_id: id }).then(raw => {
      if (!active) return;
      const payload = raw as { review_history?: Round[]; step_titles?: Record<string, string> };
      const history = payload.review_history ?? [];
      stepTitles = payload.step_titles ?? {};
      const selected = history.filter(r => r.kind === scope);
      const end = subject ? selected.findIndex(r => r.subject_id === subject || r.document_id === subject) + 1 : selected.length;
      rounds = selected.slice(0, end);
    }).catch(() => { if (active) failed = true; });
    return () => { active = false; };
  });
  const latest = $derived(rounds.at(-1));
  const count = $derived(rounds.reduce((total, r) => total + r.issues.length, 0));
  const verdict = (v: string) => v === "request_changes" ? "Request changes" : v === "approve" ? "Approve" : "Reject";
  const plain = (text: string) => humanizePlanText(text, stepTitles);
</script>

{#if latest}
  {@const summaryText = `Review · ${kind === "plan" ? "Plan" : "Changes"} · ${latest.settled === "accept" ? "Accepted (settled)" : verdict(latest.verdict)} · ${count} ${count === 1 ? "comment" : "comments"}${documentId ? " · View thread" : ""}`}
  <details bind:open class="card my-1 p-3 text-xs">
    <summary class="cursor-pointer font-semibold" aria-label={summaryText} data-testid="review-thread-toggle">{summaryText}</summary>
    {#each rounds as round, n (round.document_id)}
      <section class="mt-3 border-t border-line pt-2" aria-label={'Review round ' + (n + 1)}>
        {#if round.settled === "accept"}
          <p class="mb-2">This review was accepted through settlement. {round.settled_reason ? plain(round.settled_reason) : ""}</p>
        {/if}
        {#each round.reviewers.length ? round.reviewers : [{provider: null, account: null, ...round}] as reviewer, reviewerIndex (reviewerIndex)}
          <h4 class="font-semibold">{formatReviewerLabel(reviewer.provider, reviewer.account, i18n.t("review.reviewerFallback"))} · {verdict(reviewer.verdict)}</h4>
          <p class="whitespace-pre-wrap">{plain(reviewer.summary)}</p>
          <ol class="list-decimal space-y-1 ps-5">
            {#each reviewer.issues as issue (issue.id)}
              {@const desc = plain(issue.description)}
              {@const action = issue.proposedAction ? plain(issue.proposedAction) : ""}
              <li><strong class="capitalize">{issue.severity}</strong> · {desc}
                {#if action && action !== desc}<p>{action}</p>{/if}
              </li>
            {/each}
          </ol>
        {/each}
        {#if round.responses?.length || round.changes.length}
          <h4 class="mt-2 font-semibold">{kind === "plan" ? "Planner" : "Implementer"} response</h4>
          {#each round.responses ?? [] as answer, responseIndex (responseIndex)}
            {@const index = round.issues.findIndex(issue => issue.id === answer.issueId)}
            <p>{index >= 0 ? 'Comment ' + (index + 1) + ' · ' : ''}{plain(answer.response)}</p>
          {/each}
          {#each round.changes as change, changeIndex (changeIndex)}
            <p>{plain(change)}</p>
          {/each}
        {/if}
      </section>
    {/each}
  </details>
{:else if expanded && !failed}
  <p class="px-2 py-1 text-xs text-muted">Waiting for the review.</p>
{/if}
{#if failed}
  <p class="text-xs">{latest ? "Couldn’t refresh the review." : "Couldn’t load the review."} <button data-testid="review-thread-retry" class="btn" onclick={() => retry++}>Try again</button></p>
{/if}
