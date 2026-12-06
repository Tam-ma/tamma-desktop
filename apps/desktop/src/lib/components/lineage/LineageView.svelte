<!--
  Document Lineage inspector (D6-3 AC9–AC11). Issue-anchored chain from
  tammad's `document.lineage` projection, generations left → right, all 17
  typed kinds accounted for. Selecting a node loads its revision lineage
  (parent → child revisions with schema version and digest), inputs,
  children, reviews and lifecycle transitions; selection survives data
  refresh (stable ids). ⌘E copies the chain as markdown — a pure client
  render of the projection.
-->
<script lang="ts">
  import { plainText } from "../../text-entry";
  import { i18n } from "../../i18n/i18n.svelte";
  import { copyText } from "../../shell/handoff";
  import { exportMarkdown, generations, normalizeLineage, ringPhase, typeCoverage, typeName, type DocumentLineage, type RingPhase } from "../../lineage/model";
  import { normalizeDocuments, type WorkDocument } from "../../connectors/model";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import Icon from "../primitives/Icon.svelte";

  let issueId = $state("TAM-32");
  let docs = $state<WorkDocument[] | null>(null);
  let error = $state<string | null>(null);
  let detail = $state<DocumentLineage | null>(null);
  let detailError = $state<string | null>(null);
  let selectSeq = 0;

  const cols = $derived(docs ? generations(docs) : []);
  const coverage = $derived(docs ? typeCoverage(docs) : []);

  async function load(): Promise<void> {
    error = null;
    try {
      const raw = await daemon.request("daemon_call", { op: { op: "document_lineage", issue_id: issueId.trim() } });
      docs = normalizeDocuments(raw);
      if (ui.lineageDocument && !docs.some((d) => d.id === ui.lineageDocument)) ui.lineageDocument = null;
      if (ui.lineageDocument) {
        void select(ui.lineageDocument);
      } else {
        selectSeq += 1;
        detail = null;
        detailError = null;
      }
    } catch (e) {
      selectSeq += 1;
      docs = [];
      detail = null;
      detailError = null;
      error = e instanceof Error ? e.message : String(e);
    }
  }
  async function select(id: string): Promise<void> {
    const gen = ++selectSeq;
    ui.lineageDocument = id;
    detailError = null;
    try {
      const loaded = normalizeLineage(await daemon.request("daemon_call", { op: { op: "document_lineage", document_id: id } }));
      if (gen !== selectSeq) return;
      detail = loaded;
    } catch (e) {
      if (gen !== selectSeq) return;
      detail = null;
      detailError = e instanceof Error ? e.message : String(e);
    }
  }
  async function exportChain(): Promise<void> {
    if (!docs) return;
    const ok = await copyText(exportMarkdown(issueId, docs));
    ui.notice = { level: "info", message: ok ? i18n.t("lineage.exported") : i18n.t("lineage.exportFailed") };
  }
  $effect(() => {
    if (daemon.connection.phase === "connected" && docs === null) void load();
  });
  function onKeydown(e: KeyboardEvent): void {
    if ((e.metaKey || e.ctrlKey) && !e.shiftKey && e.key.toLowerCase() === "e") {
      e.preventDefault();
      void exportChain();
    }
  }
  const RING: Record<RingPhase, string> = {
    produced: "text-muted",
    validating: "text-muted",
    validated: "text-info",
    "in-review": "text-warn",
    revising: "text-warn",
    accepted: "text-ok",
    escalated: "text-danger",
  };
</script>

<svelte:window onkeydown={onKeydown} />

<div class="flex flex-col gap-4 p-5" data-testid="lineage-view">
  <form class="flex flex-wrap items-center gap-2" onsubmit={(e) => { e.preventDefault(); docs = null; void load(); }}>
    <label class="flex items-center gap-2 text-xs"><span class="text-muted">{i18n.t("lineage.issue")}</span><input {...plainText} class="field !h-7 !w-40 font-mono" bind:value={issueId} /></label>
    <button type="submit" class="btn btn-sm"><Icon name="refresh" size={13} />{i18n.t("lineage.load")}</button>
    <button type="button" class="btn btn-sm btn-ghost ms-auto" onclick={() => void exportChain()} disabled={!docs?.length}><Icon name="upload" size={13} />{i18n.t("lineage.export")} <span class="kbd">⌘E</span></button>
  </form>

  {#if error}<p class="text-xs text-warn" role="alert">{i18n.t("lineage.error", { reason: error })}</p>{/if}

  {#if docs === null}
    <p class="text-xs text-muted" role="status">{i18n.t("connectors.loading")}</p>
  {:else if docs.length === 0}
    <section class="card flex flex-col items-center gap-2 p-10 text-center text-xs text-muted" aria-labelledby="lineage-empty" data-testid="lineage-empty">
      <Icon name="layers" size={26} class="text-faint" />
      <h2 id="lineage-empty" class="text-sm font-semibold text-fg">{i18n.t("lineage.emptyTitle")}</h2>
      {i18n.t("lineage.emptyBody")}
    </section>
  {:else}
    <ul class="flex flex-wrap gap-1" aria-label={i18n.t("lineage.coverage")} data-testid="lineage-coverage">
      {#each coverage as c (c.type)}
        <li class="chip !h-5 text-2xs {c.count ? '' : 'text-muted'}" data-type={c.type}>{typeName(c.type)} <span class="font-mono">{c.count}</span></li>
      {/each}
    </ul>
    <div class="flex gap-3 overflow-x-auto pb-2" role="list" aria-label={i18n.t("lineage.chain")}>
      {#each cols as col, gi (gi)}
        <div class="flex min-w-48 flex-col gap-1.5" role="listitem">
          <h3 class="eyebrow">{i18n.t("lineage.generation", { n: gi + 1 })}</h3>
          {#each col as d (d.id)}
            {@const phase = ringPhase(d.state)}
            <button type="button" class="card flex flex-col items-start gap-0.5 p-2 text-start text-xs {ui.lineageDocument === d.id ? 'ring-2 ring-accent' : 'hover:border-border'}" aria-pressed={ui.lineageDocument === d.id} onclick={() => void select(d.id)} data-testid="lineage-node-{d.id}">
              <span class="flex w-full items-center gap-1.5"><span class="font-medium">{typeName(d.type)}</span><span class="ms-auto text-2xs {RING[phase]}">{i18n.t(`lineage.phase.${phase}`)}</span></span>
              <span class="w-full truncate text-2xs text-muted">{d.title}</span>
              <span class="font-mono text-2xs text-faint">r{d.revision} · v{d.schemaVersion}</span>
            </button>
          {/each}
        </div>
      {/each}
    </div>

    {#if detailError}<p class="text-xs text-warn" role="alert">{detailError}</p>{/if}
    {#if detail}
      {@const doc = detail.document}
      <section class="card flex flex-col gap-3 p-4 text-xs" aria-labelledby="lineage-detail-title" data-testid="lineage-detail">
        <div class="flex flex-wrap items-center gap-2">
          <h2 id="lineage-detail-title" class="text-sm font-semibold">{typeName(doc.type)} · {doc.title}</h2>
          <button type="button" class="btn btn-sm ms-auto" onclick={() => ui.openView("inbox")} data-testid="lineage-open-reading-room"><Icon name="book" size={13} />{i18n.t("lineage.openReadingRoom")}</button>
        </div>
        <dl class="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1">
          <dt class="text-muted">{i18n.t("lineage.documentId")}</dt><dd class="font-mono">{doc.id}</dd>
          <dt class="text-muted">{i18n.t("lineage.schema")}</dt><dd class="font-mono">v{doc.schemaVersion}</dd>
          <dt class="text-muted">{i18n.t("lineage.digest")}</dt><dd class="font-mono break-all" dir="ltr" data-testid="lineage-digest">{doc.digest}</dd>
          <dt class="text-muted">{i18n.t("lineage.workflow")}</dt><dd class="font-mono">{detail.workflowId}</dd>
        </dl>
        <div>
          <h3 class="eyebrow mb-1">{i18n.t("lineage.revisions")}</h3>
          <ol class="flex flex-col gap-1" data-testid="lineage-revisions">
            {#each detail.revisions as r (r.id)}
              <li class="flex items-center gap-2 font-mono text-2xs">
                {#if r.parentRevision}<span class="text-faint">r{r.parentRevision} →</span>{/if}
                <span class="font-semibold">r{r.revision}</span>
                <span class="text-muted">{r.state}</span>
                <span class="ms-auto truncate text-faint" dir="ltr">{r.digest.slice(0, 23)}…</span>
              </li>
            {/each}
          </ol>
        </div>
        <div class="grid gap-3 sm:grid-cols-3">
          {#each [{ key: "lineage.parents", list: detail.parents }, { key: "lineage.children", list: detail.children }, { key: "lineage.reviews", list: detail.reviews }] as group (group.key)}
            <div>
              <h3 class="eyebrow mb-1">{i18n.t(group.key as "lineage.parents")}</h3>
              <ul class="flex flex-col gap-0.5">
                {#each group.list as p (p.id)}
                  <li><button type="button" class="text-start text-2xs text-accent-2 hover:underline" onclick={() => void select(p.id)}>{typeName(p.type)} · r{p.revision}</button></li>
                {:else}
                  <li class="text-2xs text-faint">{i18n.t("lineage.none")}</li>
                {/each}
              </ul>
            </div>
          {/each}
        </div>
        {#if detail.transitions.length}
          <div>
            <h3 class="eyebrow mb-1">{i18n.t("lineage.transitions")}</h3>
            <ol class="flex flex-col gap-0.5 text-2xs">
              {#each detail.transitions as tr, i (i)}
                <li class="flex gap-2"><span class="font-mono text-faint">{tr.at ? i18n.time(tr.at) : "—"}</span><span>{tr.from ?? "∅"} → {tr.to}</span><span class="text-muted">{tr.reason}</span></li>
              {/each}
            </ol>
          </div>
        {/if}
      </section>
    {/if}
  {/if}
</div>
