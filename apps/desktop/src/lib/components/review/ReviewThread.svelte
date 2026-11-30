<script lang="ts">
  import { daemon } from "../../stores/daemon.svelte";
  import type { ReviewKind } from "../../ipc/types";

  interface Issue { id: string; severity: string; description: string; proposedAction?: string }
  interface Reviewer { provider?: string; account?: string; verdict: string; summary: string; issues: Issue[] }
  interface Round {
    kind: ReviewKind; document_id: string; subject_id: string; verdict: string; summary: string; issues: Issue[];
    reviewers: Reviewer[]; responses: { issueId: string; response: string }[] | null; changes: string[];
  }
  let { workflowId, kind, version = "", documentId, expanded = false }: {
    workflowId: string; kind: ReviewKind; version?: string; documentId?: string | null | undefined; expanded?: boolean
  } = $props();
  let rounds = $state<Round[]>([]);
  let failed = $state(false);
  let retry = $state(0);
  $effect(() => {
    const id = workflowId;
    const scope = kind;
    const subject = documentId;
    void version;
    void retry;
    let active = true;
    failed = false;
    rounds = [];
    daemon.call({ op: "workflow_status", workflow_id: id }).then(raw => {
      if (!active) return;
      const history = (raw as {review_history?: Round[]}).review_history ?? [];
      const selected = history.filter(r => r.kind === scope);
      const end = subject ? selected.findIndex(r => r.subject_id === subject || r.document_id === subject) + 1 : selected.length;
      rounds = selected.slice(0, end);
    }).catch(() => { if (active) failed = true; });
    return () => { active = false; };
  });
  const latest = $derived(rounds.at(-1));
  const count = $derived(rounds.reduce((total, r) => total + r.issues.length, 0));
  const verdict = (v: string) => v === "request_changes" ? "Request changes" : v === "approve" ? "Approve" : "Reject";
  const toolName = (v?: string) => v === "codex" ? "Codex" : v === "claude" ? "Claude" : v;
</script>

{#if latest}
  <details open={expanded} class="card my-1 p-3 text-xs">
    <summary class="cursor-pointer font-semibold">Review · {kind === "plan" ? "Plan" : "Changes"} · {verdict(latest.verdict)} · {count} {count === 1 ? "comment" : "comments"}{documentId ? " · View thread" : ""}</summary>
    {#each rounds as round, n (round.document_id)}
      <section class="mt-3 border-t border-line pt-2" aria-label={'Review round ' + (n + 1)}>
        {#each round.reviewers.length ? round.reviewers : [{provider: null, account: null, ...round}] as reviewer, reviewerIndex (reviewerIndex)}
          <h4 class="font-semibold">{toolName(reviewer.provider ?? undefined) || "Reviewer"}{reviewer.account ? ' · ' + reviewer.account : ''} · {verdict(reviewer.verdict)}</h4>
          <p class="whitespace-pre-wrap">{reviewer.summary}</p>
          <ol class="list-decimal space-y-1 ps-5">
            {#each reviewer.issues as issue (issue.id)}
              <li><strong class="capitalize">{issue.severity}</strong> · {issue.description}
                {#if issue.proposedAction && issue.proposedAction !== issue.description}<p>{issue.proposedAction}</p>{/if}
              </li>
            {/each}
          </ol>
        {/each}
        {#if round.responses?.length || round.changes.length}
          <h4 class="mt-2 font-semibold">{kind === "plan" ? "Planner" : "Implementer"} response</h4>
          {#each round.responses ?? [] as answer, responseIndex (responseIndex)}
            {@const index = round.issues.findIndex(issue => issue.id === answer.issueId)}
            <p>{index >= 0 ? 'Comment ' + (index + 1) + ' · ' : ''}{answer.response}</p>
          {/each}
          {#each round.changes as change, changeIndex (changeIndex)}
            <p>{change}</p>
          {/each}
        {/if}
      </section>
    {/each}
  </details>
{:else if failed}
  <p class="text-xs">Couldn’t load the review. <button class="btn" onclick={() => retry++}>Try again</button></p>
{:else if expanded}
  <p class="px-2 py-1 text-xs text-muted">Waiting for the review.</p>
{/if}
