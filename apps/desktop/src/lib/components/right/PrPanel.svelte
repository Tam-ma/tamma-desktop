<!--
  D5-4 PR status: live PR (`forge.pr.read`), CI checks (`forge.ci.checks`),
  branch stack layers (`stack.status`) and revision-bound review comments.
  Each comment records the head SHA it was written against; when the head
  moves it is marked stale and is not posted. Posting needs an explicit
  confirmation, sent as `confirmed: true`.
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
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

  const ready = $derived(postable(comments, headSha));
  const ciState = $derived(rollup(checks));

  async function load(): Promise<void> {
    if (!repo) return;
    loading = true;
    error = null;
    try {
      const [p, c] = await Promise.all([
        daemon.request("daemon_call", { op: { op: "pr_read", repo, number } }),
        daemon.request("daemon_call", { op: { op: "ci_checks", repo, number } }),
      ]);
      pr = normalizePr(p);
      const ci = normalizeChecks(c);
      checks = ci.checks;
      headSha = ci.headSha || pr?.headSha || "";
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      loading = false;
    }
    try {
      const st = normalizeStack(await daemon.request("daemon_call", { op: { op: "stack_status", stack_id: stackId } }));
      stack = { health: st.health, layers: st.layers };
      stackError = null;
    } catch (e) {
      stack = null;
      stackError = e instanceof Error ? e.message : String(e);
    }
  }
  $effect(() => {
    void [repo, number, stackId];
    void load();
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
    posting = true;
    postMsg = null;
    try {
      await daemon.request("daemon_call", {
        op: { op: "pr_review", repo, number, commit_sha: headSha, body: summary.trim(), comments: ready.map((c) => ({ path: c.path, line: c.line, body: c.body })), confirmed: true },
      });
      const sent = new Set(ready.map((c) => c.id));
      comments = comments.filter((c) => !sent.has(c.id));
      postMsg = { ok: true, text: i18n.t("pr.posted", { count: sent.size, commit: i18n.ltr(headSha.slice(0, 7)) }) };
      confirm = false;
      summary = "";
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
    <p class="text-faint">{i18n.t("pr.noRepo")}</p>
  {:else}
    <div class="flex items-center gap-2">
      <span class="min-w-0 flex-1 truncate font-semibold">{pr ? `#${pr.number} ${pr.title}` : `#${number}`}</span>
      <button type="button" class="icon-btn" aria-label={i18n.t("pr.refresh")} disabled={loading} onclick={() => void load()}><Icon name="refresh" size={14} /></button>
    </div>
    {#if error}<p class="mt-1 text-danger" role="alert">{error}</p>{/if}
    {#if pr}
      <p class="mt-0.5 font-mono text-2xs text-faint"><bdi dir="ltr">{pr.headRef} → {pr.baseRef} · {headSha.slice(0, 7)}</bdi>{#if pr.stale}{" · "}{i18n.t("limits.stale")}{/if}</p>
      {#if pr.blockers.length}
        <ul class="mt-2 flex flex-wrap gap-1" aria-label={i18n.t("pr.blockers")}>
          {#each pr.blockers as bl (bl)}
            <li class="chip !h-5 text-2xs text-warn"><bdi>{bl}</bdi></li>
          {/each}
        </ul>
      {/if}
    {/if}

    <h4 class="eyebrow mt-3 mb-1 flex items-center gap-1.5">{i18n.t("pr.ciChecks")} <span class={tone(ciState)}>· <bdi>{ciState}</bdi></span></h4>
    <ul class="flex flex-col gap-0.5" data-testid="ci-checks">
      {#each checks as c (c.id)}
        <li class="flex items-center gap-2 rounded px-1.5 py-0.5">
          <span class={tone(c.state)}><Icon name={glyph(c.state)} size={13} stroke={2.25} /></span>
          <span class="min-w-0 flex-1 truncate" dir="auto">{c.name}</span>
          {#if c.attempt > 1}<span class="text-2xs text-faint">{i18n.t("pr.attempt", { attempt: c.attempt })}</span>{/if}
        </li>
      {:else}
        <li class="text-faint">{i18n.t("pr.noChecks")}</li>
      {/each}
    </ul>

    <h4 class="eyebrow mt-3 mb-1">{i18n.t("pr.stack")}</h4>
    {#if stack}
      <ol class="flex flex-col gap-0.5" data-testid="stack-layers" aria-label={i18n.t("pr.stackLayers")}>
        {#each stack.layers as l, i (l.branch)}
          <li class="flex items-center gap-2 rounded px-1.5 py-0.5">
            <span class="w-4 text-end font-mono text-2xs text-faint">{i18n.number(i + 1)}</span>
            <span class="min-w-0 flex-1 truncate font-mono text-2xs" dir="ltr">{l.branch}</span>
            {#if l.number !== null}<bdi class="text-2xs text-muted">#{l.number} {l.state}</bdi>{/if}
            {#if l.needsRestack}<span class="chip !h-5 text-2xs text-warn">{i18n.t("pr.needsRestack")}</span>{/if}
          </li>
        {/each}
      </ol>
      <p class="mt-1 text-2xs text-faint">{i18n.t("pr.stackHealth", { health: stack.health.replace(/_/g, " ") })}</p>
    {:else}
      <p class="text-faint">{stackError ? i18n.t("pr.noStack", { reason: stackError }) : i18n.t("pr.stackLoading")}</p>
    {/if}

    <h4 class="eyebrow mt-3 mb-1">{i18n.t("pr.comments")}</h4>
    <form class="grid grid-cols-[1fr_4rem] gap-1.5" onsubmit={addComment} aria-label={i18n.t("pr.comment.add")}>
      <input class="field font-mono text-xs" dir="ltr" placeholder="path/to/file.ts" bind:value={path} aria-label={i18n.t("pr.comment.path")} />
      <input class="field text-xs" dir="ltr" placeholder={i18n.t("pr.comment.linePlaceholder")} inputmode="numeric" bind:value={line} aria-label={i18n.t("pr.comment.line")} />
      <textarea class="field col-span-2 min-h-14 text-xs" dir="auto" placeholder={i18n.t("pr.comment.body")} bind:value={body} aria-label={i18n.t("pr.comment.body")}></textarea>
      <button type="submit" class="btn btn-sm col-span-2 justify-center" disabled={!headSha}>{i18n.t("pr.comment.addOn", { commit: headSha ? i18n.ltr(headSha.slice(0, 7)) : "…" })}</button>
    </form>
    {#if comments.length}
      <ul class="mt-2 flex flex-col gap-1" data-testid="review-comments">
        {#each comments as c (c.id)}
          <li class="rounded-md border border-line px-2 py-1 {isStale(c, headSha) ? 'text-muted' : ''}" data-testid="review-comment" data-stale={isStale(c, headSha) || undefined}>
            <p class="flex items-center gap-2 font-mono text-2xs text-faint"><bdi dir="ltr">{c.path}:{c.line} · {c.sha.slice(0, 7)}</bdi>{#if isStale(c, headSha)}<span class="text-warn">{i18n.t("pr.comment.stale")}</span>{/if}</p>
            <p>{c.body}</p>
          </li>
        {/each}
      </ul>
      <textarea class="field mt-2 min-h-12 text-xs" dir="auto" placeholder={i18n.t("pr.summaryPlaceholder")} bind:value={summary} aria-label={i18n.t("pr.summary")}></textarea>
      <label class="mt-1.5 flex items-center gap-2 text-xs text-muted"><input type="checkbox" bind:checked={confirm} /> {i18n.count("pr.postAsMe", ready.length)}</label>
      <button type="button" class="btn btn-sm btn-primary mt-1.5" disabled={!confirm || posting || ready.length === 0} onclick={() => void post()}>{posting ? i18n.t("pr.posting") : i18n.t("pr.post")}</button>
    {/if}
    {#if postMsg}<p class="mt-1.5 {postMsg.ok ? 'text-ok' : 'text-danger'}" role={postMsg.ok ? "status" : "alert"}>{postMsg.text}</p>{/if}
  {/if}
</div>
