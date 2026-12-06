<!--
  D5-4 PR status: live PR (`forge.pr.read`), CI checks (`forge.ci.checks`),
  branch stack layers (`stack.status`) and revision-bound review comments.
  Each comment records the head SHA it was written against; when the head
  moves it is marked stale and is not posted. Posting needs an explicit
  confirmation, sent as `confirmed: true`.
-->
<script lang="ts">
  import { plainText } from "../../text-entry";
  import { isStale, normalizeChecks, normalizePr, normalizeStack, postable, rollup, type CheckView, type PrView, type ReviewComment, type StackLayer } from "../../inspect/pr";
  import { daemon } from "../../stores/daemon.svelte";
  import Icon from "../primitives/Icon.svelte";

  let { repo, number, stackId }: { repo: string | null; number: number; stackId: string } = $props();

  let pr = $state<PrView | null>(null);
  let checks = $state<CheckView[]>([]);
  let headSha = $state("");
  let stack = $state<{ health: string; layers: StackLayer[] } | null>(null);
  let error = $state<string | null>(null);
  let stackError = $state<string | null>(null);
  let loading = $state(false);

  let comments = $state<ReviewComment[]>([]);
  let path = $state("");
  let line = $state("");
  let body = $state("");
  let summary = $state("");
  let confirm = $state(false);
  let posting = $state(false);
  let postMsg = $state<{ ok: boolean; text: string } | null>(null);
  let seq = 0;
  let loadSeq = 0;

  const ready = $derived(postable(comments, headSha));
  const ciState = $derived(rollup(checks));

  async function load(): Promise<void> {
    const gen = ++loadSeq;
    const currentRepo = repo;
    const currentNumber = number;
    const currentStackId = stackId;
    if (!currentRepo) {
      loading = false;
      return;
    }
    loading = true;
    error = null;
    try {
      const [p, c] = await Promise.all([
        daemon.request("daemon_call", { op: { op: "pr_read", repo: currentRepo, number: currentNumber } }),
        daemon.request("daemon_call", { op: { op: "ci_checks", repo: currentRepo, number: currentNumber } }),
      ]);
      if (gen !== loadSeq) return;
      pr = normalizePr(p);
      const ci = normalizeChecks(c);
      checks = ci.checks;
      headSha = ci.headSha || pr?.headSha || "";
    } catch (e) {
      if (gen !== loadSeq) return;
      error = e instanceof Error ? e.message : String(e);
    } finally {
      if (gen === loadSeq) loading = false;
    }
    try {
      const st = normalizeStack(await daemon.request("daemon_call", { op: { op: "stack_status", stack_id: currentStackId } }));
      if (gen !== loadSeq) return;
      stack = { health: st.health, layers: st.layers };
      stackError = null;
    } catch (e) {
      if (gen !== loadSeq) return;
      stack = null;
      stackError = e instanceof Error ? e.message : String(e);
    }
  }
  $effect(() => {
    void [repo, number, stackId];
    void load();
    return () => {
      loadSeq += 1;
    };
  });

  function addComment(e: SubmitEvent): void {
    e.preventDefault();
    const ln = Number(line);
    if (!path.trim() || !Number.isInteger(ln) || ln < 1 || !body.trim() || !headSha) return;
    comments = [...comments, { id: `c${++seq}`, path: path.trim(), line: ln, body: body.trim(), sha: headSha }];
    line = "";
    body = "";
  }

  async function post(): Promise<void> {
    if (!repo || !confirm || ready.length === 0) return;
    const batch = ready.slice();
    const batchSha = headSha;
    const submittedSummary = summary;
    const sent = new Set(batch.map((c) => c.id));
    posting = true;
    postMsg = null;
    try {
      await daemon.request("daemon_call", {
        op: { op: "pr_review", repo, number, commit_sha: batchSha, body: submittedSummary.trim(), comments: batch.map((c) => ({ path: c.path, line: c.line, body: c.body })), confirmed: true },
      });
      comments = comments.filter((c) => !sent.has(c.id));
      postMsg = { ok: true, text: `Posted ${sent.size} comment${sent.size === 1 ? "" : "s"} on ${batchSha.slice(0, 7)}.` };
      confirm = false;
      if (summary === submittedSummary) summary = "";
    } catch (e) {
      postMsg = { ok: false, text: e instanceof Error ? e.message : String(e) };
    } finally {
      posting = false;
    }
  }

  const tone = (s: string) => (s === "passing" ? "text-ok" : s === "failing" ? "text-danger" : s === "skipped" ? "text-faint" : "text-warn");
  const glyph = (s: string): "check" | "x" | "circleDashed" => (s === "passing" ? "check" : s === "failing" ? "x" : "circleDashed");
</script>

<div class="min-h-0 flex-1 overflow-y-auto p-3 text-xs" data-testid="pr-panel">
  {#if !repo}
    <p class="text-faint">This project's PR link doesn't name a forge repository, so live PR status is unavailable.</p>
  {:else}
    <div class="flex items-center gap-2">
      <span class="min-w-0 flex-1 truncate font-semibold">{pr ? `#${pr.number} ${pr.title}` : `#${number}`}</span>
      <button type="button" class="icon-btn" aria-label="Refresh PR status" disabled={loading} onclick={() => void load()}><Icon name="refresh" size={14} /></button>
    </div>
    {#if error}<p class="mt-1 text-danger" role="alert">{error}</p>{/if}
    {#if pr}
      <p class="mt-0.5 font-mono text-2xs text-faint">{pr.headRef} → {pr.baseRef} · {headSha.slice(0, 7)}{pr.stale ? " · stale" : ""}</p>
      {#if pr.blockers.length}
        <ul class="mt-2 flex flex-wrap gap-1" aria-label="Merge blockers">
          {#each pr.blockers as bl (bl)}
            <li class="chip !h-5 text-2xs text-warn">{bl}</li>
          {/each}
        </ul>
      {/if}
    {/if}

    <h4 class="eyebrow mt-3 mb-1 flex items-center gap-1.5">CI checks <span class={tone(ciState)}>· {ciState}</span></h4>
    <ul class="flex flex-col gap-0.5" data-testid="ci-checks">
      {#each checks as c (c.id)}
        <li class="flex items-center gap-2 rounded px-1.5 py-0.5">
          <span class={tone(c.state)}><Icon name={glyph(c.state)} size={13} stroke={2.25} /></span>
          <span class="min-w-0 flex-1 truncate">{c.name}</span>
          {#if c.attempt > 1}<span class="text-2xs text-faint">attempt {c.attempt}</span>{/if}
        </li>
      {:else}
        <li class="text-faint">No checks reported.</li>
      {/each}
    </ul>

    <h4 class="eyebrow mt-3 mb-1">Branch stack</h4>
    {#if stack}
      <ol class="flex flex-col gap-0.5" data-testid="stack-layers" aria-label="Stack layers, base first">
        {#each stack.layers as l, i (l.branch)}
          <li class="flex items-center gap-2 rounded px-1.5 py-0.5">
            <span class="w-4 text-right font-mono text-2xs text-faint">{i + 1}</span>
            <span class="min-w-0 flex-1 truncate font-mono text-2xs">{l.branch}</span>
            {#if l.number !== null}<span class="text-2xs text-muted">#{l.number} {l.state}</span>{/if}
            {#if l.needsRestack}<span class="chip !h-5 text-2xs text-warn">needs restack</span>{/if}
          </li>
        {/each}
      </ol>
      <p class="mt-1 text-2xs text-faint">Health: {stack.health.replace(/_/g, " ")}</p>
    {:else}
      <p class="text-faint">{stackError ? `No stack for this branch (${stackError}).` : "Reading stack…"}</p>
    {/if}

    <h4 class="eyebrow mt-3 mb-1">Review comments</h4>
    <form class="grid grid-cols-[1fr_4rem] gap-1.5" onsubmit={addComment} aria-label="Add review comment">
      <input {...plainText} class="field font-mono text-xs" placeholder="path/to/file.ts" bind:value={path} aria-label="Comment file path" />
      <input {...plainText} class="field text-xs" placeholder="line" inputmode="numeric" bind:value={line} aria-label="Comment line" />
      <textarea {...plainText} class="field col-span-2 min-h-14 text-xs" placeholder="Comment" bind:value={body} aria-label="Comment body"></textarea>
      <button type="submit" class="btn btn-sm col-span-2 justify-center" disabled={!headSha}>Add comment on {headSha ? headSha.slice(0, 7) : "…"}</button>
    </form>
    {#if comments.length}
      <ul class="mt-2 flex flex-col gap-1" data-testid="review-comments">
        {#each comments as c (c.id)}
          <li class="rounded-md border border-line px-2 py-1 {isStale(c, headSha) ? 'text-muted' : ''}" data-testid="review-comment" data-stale={isStale(c, headSha) || undefined}>
            <p class="flex items-center gap-2 font-mono text-2xs text-faint">{c.path}:{c.line} · {c.sha.slice(0, 7)}{#if isStale(c, headSha)}<span class="text-warn">stale — head moved</span>{/if}</p>
            <p>{c.body}</p>
          </li>
        {/each}
      </ul>
      <textarea {...plainText} class="field mt-2 min-h-12 text-xs" placeholder="Review summary (optional)" bind:value={summary} aria-label="Review summary"></textarea>
      <label class="mt-1.5 flex items-center gap-2 text-xs text-muted"><input type="checkbox" bind:checked={confirm} /> Post {ready.length} comment{ready.length === 1 ? "" : "s"} to the forge as me</label>
      <button type="button" class="btn btn-sm btn-primary mt-1.5" disabled={!confirm || posting || ready.length === 0} onclick={() => void post()}>{posting ? "Posting…" : "Post review"}</button>
    {/if}
    {#if postMsg}<p class="mt-1.5 {postMsg.ok ? 'text-ok' : 'text-danger'}" role={postMsg.ok ? "status" : "alert"}>{postMsg.text}</p>{/if}
  {/if}
</div>
