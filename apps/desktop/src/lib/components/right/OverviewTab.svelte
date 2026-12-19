<!--
  Right-Pane default "Overview" tab (D15-26):
  1. Live status summary (done · waiting & on whom · what's next · stale flags) with source links
  2. Current tasks grouped by user and active agent/role
  3. Epics & stories live status tree (expand/collapse, colour + icon/label, branch rollup)
  4. Task queue subway line map (done filled, "You are here", planned, parallel branches & fan-in, RTL)
  5. Active Spec, Design & Plan documents with accepted state (opens inline in the pane)

  Updates reactively from committed DCB events (never polls) and works offline without a Tamma account.
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import { lawhAccess } from "../../lawh/access.svelte";
  import {
    buildOverviewModel,
    formatDocumentBody,
    STATUS_META,
    type OverviewDocItem,
    type OverviewNodeTarget,
    type OverviewTreeNode,
    type SourceLink,
  } from "../../overview/model";
  import { openExternal } from "../../shell/open-external";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import Icon from "../primitives/Icon.svelte";
  import OverviewTree from "./OverviewTree.svelte";
  import SubwayQueueMap from "./SubwayQueueMap.svelte";

  const model = $derived(
    buildOverviewModel({
      state: daemon.state,
      approvals: daemon.approvals,
      lawhEnabled: lawhAccess.on,
      subThreads: daemon.projectSubThreads,
      t: (k, p) => i18n.t(k, p),
    }),
  );

  let selectedDoc = $state<{ title: string; docType?: string; body: string; source?: SourceLink; loading?: boolean } | null>(null);
  let previewEl = $state<HTMLElement | null>(null);
  let previewSeq = 0;
  let previewOpener: HTMLElement | null = null;

  /** Shows a preview; returns its sequence number so a late document fetch can't overwrite a newer preview. */
  function showPreview(doc: { title: string; docType?: string; body: string; source?: SourceLink; loading?: boolean }): number {
    const seq = ++previewSeq;
    const active = typeof document !== "undefined" ? document.activeElement : null;
    previewOpener = active instanceof HTMLElement ? active : null;
    selectedDoc = doc;
    queueMicrotask(() => {
      if (previewEl) {
        if (typeof previewEl.scrollIntoView === "function") {
          previewEl.scrollIntoView({ block: "nearest", behavior: "auto" });
        }
        previewEl.focus({ preventScroll: true });
      }
    });
    return seq;
  }

  function closePreview(): void {
    selectedDoc = null;
    previewSeq++;
    const opener = previewOpener;
    previewOpener = null;
    if (opener?.isConnected) opener.focus();
  }

  async function hydrateDocument(docId: string, seq: number, fallbackBody: string): Promise<void> {
    if (daemon.connection.phase !== "connected") return;
    try {
      const res = (await daemon.call({ op: "document_get", document_id: docId })) as Record<string, unknown> | null;
      if (seq !== previewSeq || !selectedDoc) return;
      // `document_get` answers `{ envelope: { documentId, documentType, revision, body } }`.
      const env = res?.["envelope"] as Record<string, unknown> | undefined;
      // Only the document's own body is shown; never the response envelope.
      const formatted = formatDocumentBody(env?.["body"] as Record<string, unknown> | undefined);
      selectedDoc = {
        ...selectedDoc,
        body: formatted ?? fallbackBody,
        loading: false,
      };
    } catch {
      if (seq === previewSeq && selectedDoc) {
        selectedDoc = { ...selectedDoc, body: fallbackBody, loading: false };
      }
    }
  }

  function openSubThread(threadId: string): void {
    ui.dockTab = threadId;
    ui.setDockPanel("threads");
  }

  function openLineage(docId: string): void {
    ui.lineageDocument = docId;
    ui.openView("lineage");
  }

  function openSource(source: SourceLink): void {
    if (source.kind === "decision" && source.id) {
      if (lawhAccess.on) ui.openDecision(source.id);
      else ui.openView("inbox");
      return;
    }
    if (source.kind === "inbox") {
      ui.openView("inbox");
      return;
    }
    if (source.kind === "thread" && source.id) {
      openSubThread(source.id);
      return;
    }
    if (source.kind === "pr" && source.url) {
      void openExternal(source.url).catch(() => {});
      return;
    }
    if (source.kind === "doc" && source.id) {
      openLineage(source.id);
      return;
    }
    if (source.kind === "run" && source.id) {
      const sub = daemon.state.subThreads.find((s) => s.workflowId === source.id);
      if (sub) openSubThread(sub.id);
      else ui.openView("activity");
      return;
    }
    if (source.url) void openExternal(source.url).catch(() => {});
  }

  function handleTarget(title: string, target: OverviewNodeTarget): void {
    if (target.kind === "doc") {
      const fallback = target.body ?? i18n.t("overview.docs.previewUnavailable", { id: target.docId });
      const needsFetch = !target.body && daemon.connection.phase === "connected";
      const seq = showPreview({
        title: target.title,
        docType: target.docType,
        body: needsFetch ? i18n.t("overview.docs.loading") : fallback,
        source: { kind: "doc", label: i18n.t("overview.source.doc"), id: target.docId },
        loading: needsFetch,
      });
      if (needsFetch) void hydrateDocument(target.docId, seq, fallback);
      return;
    }
    if (target.kind === "decision") {
      if (lawhAccess.on) ui.openDecision(target.decisionId);
      else ui.openView("inbox");
      return;
    }
    if (target.kind === "thread") {
      openSubThread(target.threadId);
      return;
    }
    if (target.kind === "inbox") {
      ui.openView("inbox");
      return;
    }
    if (target.kind === "run") {
      const sub = daemon.state.subThreads.find((s) => s.workflowId === target.workflowId);
      if (sub) {
        openSubThread(sub.id);
        return;
      }
      const run = daemon.state.workflowRuns[target.workflowId];
      if (run) {
        const stages = Object.values(run.stages)
          .map((s) => {
            const label =
              s.status === "done"
                ? i18n.t("overview.status.done")
                : s.status === "error"
                  ? i18n.t("overview.status.blocked")
                  : s.status === "waiting"
                    ? i18n.t("overview.status.waitingOnPerson")
                    : i18n.t("overview.status.inProgress");
            return `- ${s.title || s.stageId}: ${label}`;
          })
          .join("\n");
        showPreview({
          title,
          body: stages || i18n.t("overview.run.noStages"),
          source: { kind: "run", label: i18n.t("overview.source.run"), id: run.workflowId },
        });
      }
      return;
    }
    if (target.kind === "pr" && target.url) {
      void openExternal(target.url).catch(() => {});
    }
  }

  /** Whether clicking a source does something; otherwise it renders as plain text. */
  function sourceActionable(source: SourceLink): boolean {
    if (source.kind === "inbox") return true;
    if (source.kind === "event") return Boolean(source.url);
    return Boolean(source.id || source.url);
  }

  function docTypeLabel(docType: string | undefined): string {
    if (docType === "spec") return i18n.t("overview.docType.spec");
    if (docType === "design") return i18n.t("overview.docType.design");
    if (docType === "plan") return i18n.t("overview.docType.plan");
    return docType ?? "";
  }

  function handleTreeSelect(node: OverviewTreeNode, target: OverviewNodeTarget): void {
    handleTarget(node.title, target);
  }

  function openDocCard(doc: OverviewDocItem): void {
    const fallback = doc.body ?? doc.summary;
    const needsFetch = !doc.body && doc.source.kind === "doc" && Boolean(doc.source.id) && daemon.connection.phase === "connected";
    const seq = showPreview({
      title: doc.title,
      docType: doc.docType,
      body: needsFetch ? i18n.t("overview.docs.loading") : fallback,
      source: doc.source,
      loading: needsFetch,
    });
    if (needsFetch && doc.source.id) void hydrateDocument(doc.source.id, seq, fallback);
  }

  function acceptanceBadge(acc: OverviewDocItem["acceptance"]): { cls: string; key: "overview.docs.accepted" | "overview.docs.inReview" | "overview.docs.draft" | "overview.docs.missing" } {
    switch (acc) {
      case "accepted":
        return { cls: "border-ok/40 bg-ok/10 text-ok", key: "overview.docs.accepted" };
      case "in_review":
        return { cls: "border-warn/40 bg-warn/10 text-warn", key: "overview.docs.inReview" };
      case "draft":
        return { cls: "border-info/40 bg-info/10 text-info", key: "overview.docs.draft" };
      default:
        return { cls: "border-border bg-surface-2 text-muted", key: "overview.docs.missing" };
    }
  }

  const hasAnyStatus = $derived(
    model.status.done.length > 0 ||
      model.status.waiting.length > 0 ||
      model.status.next.length > 0 ||
      model.status.staleFlags.length > 0,
  );
</script>

<div class="flex flex-col gap-4" data-testid="overview-tab">
  {#if model.offlineNote}
    <div
      class="flex items-start gap-2 rounded-md border border-line bg-surface-2 px-2.5 py-2 text-2xs text-muted"
      data-testid="overview-local-banner"
    >
      <Icon name="monitor" size={13} class="mt-0.5 shrink-0 text-faint" />
      <span>{i18n.t("overview.localOnlyNote")}</span>
    </div>
  {/if}

  {#if selectedDoc}
    <!-- svelte-ignore a11y_no_noninteractive_element_interactions (Esc closes the focused preview) -->
    <section
      bind:this={previewEl}
      tabindex="-1"
      onkeydown={(e) => {
        if (e.key === "Escape") {
          e.stopPropagation();
          closePreview();
        }
      }}
      class="rounded-lg border border-accent/40 bg-surface-2 p-3 text-xs focus:outline-2 focus:outline-accent"
      aria-label={selectedDoc.title}
      data-testid="overview-inline-doc"
    >
      <div class="flex items-start justify-between gap-2">
        <div class="min-w-0">
          {#if selectedDoc.docType}
            <span class="chip !h-4 text-[10px] uppercase">{docTypeLabel(selectedDoc.docType)}</span>
          {/if}
          <h3 class="mt-1 truncate text-xs font-semibold text-fg">{selectedDoc.title}</h3>
        </div>
        <button
          type="button"
          class="icon-btn !size-6 shrink-0"
          aria-label={i18n.t("overview.docs.closePreview")}
          onclick={closePreview}
          data-testid="overview-inline-doc-close"
        >
          <Icon name="x" size={13} />
        </button>
      </div>
      <pre class="mt-2 max-h-48 overflow-auto whitespace-pre-wrap break-words rounded border border-line bg-bg px-2.5 py-2 font-sans text-xs text-fg">{selectedDoc.body}</pre>
      {#if selectedDoc.source?.id && selectedDoc.source.kind === "doc"}
        <button
          type="button"
          class="btn btn-sm mt-2"
          onclick={() => openLineage(selectedDoc!.source!.id!)}
        >
          <Icon name="book" size={12} />{i18n.t("overview.docs.openInLineage")}
        </button>
      {/if}
    </section>
  {/if}

  <!-- 1. Status (live status-answer) ----------------------------------------->
  <section class="flex flex-col gap-2" aria-labelledby="ov-status-heading" data-testid="overview-status-section">
    <div class="flex items-center gap-1.5">
      <Icon name="activity" size={14} class="text-accent" />
      <h2 id="ov-status-heading" class="text-xs font-semibold text-fg">{i18n.t("overview.status.heading")}</h2>
    </div>

    {#if model.status.staleFlags.length > 0}
      <div class="flex flex-col gap-1" data-testid="overview-stale-flags">
        {#each model.status.staleFlags as flag (flag.id)}
          <div class="flex items-center justify-between gap-2 rounded-md border border-warn/40 bg-warn/10 px-2.5 py-1.5 text-2xs text-warn">
            <span class="flex min-w-0 items-center gap-1.5">
              <Icon name="alert" size={12} class="shrink-0" />
              <span class="truncate font-medium">{i18n.t("overview.status.stalePrefix")}: <bdi>{flag.text}</bdi></span>
            </span>
            {#if sourceActionable(flag.source)}
              <button
                type="button"
                class="shrink-0 underline hover:opacity-80"
                onclick={() => openSource(flag.source)}
              >
                {flag.source.label}
              </button>
            {:else}
              <span class="shrink-0">{flag.source.label}</span>
            {/if}
          </div>
        {/each}
      </div>
    {/if}

    {#if !hasAnyStatus}
      <div class="rounded-md border border-dashed border-line bg-surface-2/60 px-3 py-3 text-xs text-muted" data-testid="overview-status-empty">
        <p class="font-medium text-fg">{i18n.t("overview.status.emptyTitle")}</p>
        <p class="mt-0.5 text-2xs text-muted">{i18n.t("overview.status.emptyBody")}</p>
      </div>
    {:else}
      <div class="flex flex-col gap-2 rounded-lg border border-line bg-surface-2/50 p-2.5 text-xs">
        {#if model.status.waiting.length > 0}
          <div data-testid="overview-status-waiting">
            <p class="mb-1 flex items-center gap-1 text-[11px] font-semibold text-warn">
              <Icon name="clock" size={11} />{i18n.t("overview.status.waitingHeading")}
            </p>
            <ul class="flex flex-col gap-1">
              {#each model.status.waiting as item (item.id)}
                <li class="flex items-start justify-between gap-2 text-2xs">
                  <span class="min-w-0 flex-1 text-fg">
                    <bdi>{item.text}</bdi>
                    {#if item.waitingOn}
                      <span class="ms-1 rounded bg-warn/15 px-1 py-0.5 text-[10px] font-medium text-warn">
                        {item.waitingOn === i18n.t("overview.actor.you")
                          ? i18n.t("overview.status.waitingOnYou")
                          : i18n.t("overview.status.waitingOn", { who: item.waitingOn })}
                      </span>
                    {/if}
                  </span>
                  {#if sourceActionable(item.source)}
                    <button
                      type="button"
                      class="shrink-0 font-mono text-[10px] text-accent underline-offset-2 hover:underline"
                      onclick={() => openSource(item.source)}
                      data-testid="overview-source-link"
                    >
                      {item.source.label}
                    </button>
                  {:else}
                    <span class="shrink-0 font-mono text-[10px] text-muted" data-testid="overview-source-label">{item.source.label}</span>
                  {/if}
                </li>
              {/each}
            </ul>
          </div>
        {/if}

        {#if model.status.next.length > 0}
          <div data-testid="overview-status-next">
            <p class="mb-1 flex items-center gap-1 text-[11px] font-semibold text-accent">
              <Icon name="arrowRight" size={11} class="rtl:-scale-x-100" />{i18n.t("overview.status.nextHeading")}
            </p>
            <ul class="flex flex-col gap-1">
              {#each model.status.next as item (item.id)}
                <li class="flex items-start justify-between gap-2 text-2xs">
                  <span class="min-w-0 flex-1 text-fg"><bdi>{item.text}</bdi></span>
                  {#if sourceActionable(item.source)}
                    <button
                      type="button"
                      class="shrink-0 font-mono text-[10px] text-accent underline-offset-2 hover:underline"
                      onclick={() => openSource(item.source)}
                      data-testid="overview-source-link"
                    >
                      {item.source.label}
                    </button>
                  {:else}
                    <span class="shrink-0 font-mono text-[10px] text-muted" data-testid="overview-source-label">{item.source.label}</span>
                  {/if}
                </li>
              {/each}
            </ul>
          </div>
        {/if}

        {#if model.status.done.length > 0}
          <div data-testid="overview-status-done">
            <p class="mb-1 flex items-center gap-1 text-[11px] font-semibold text-ok">
              <Icon name="checkCircle" size={11} />{i18n.t("overview.status.doneHeading")}
            </p>
            <ul class="flex flex-col gap-1">
              {#each model.status.done as item (item.id)}
                <li class="flex items-start justify-between gap-2 text-2xs">
                  <span class="min-w-0 flex-1 text-muted"><bdi>{item.text}</bdi></span>
                  {#if sourceActionable(item.source)}
                    <button
                      type="button"
                      class="shrink-0 font-mono text-[10px] text-accent underline-offset-2 hover:underline"
                      onclick={() => openSource(item.source)}
                      data-testid="overview-source-link"
                    >
                      {item.source.label}
                    </button>
                  {:else}
                    <span class="shrink-0 font-mono text-[10px] text-muted" data-testid="overview-source-label">{item.source.label}</span>
                  {/if}
                </li>
              {/each}
            </ul>
          </div>
        {/if}
      </div>
    {/if}
  </section>

  <!-- 2. Current tasks by user / agent --------------------------------------->
  <section class="flex flex-col gap-2" aria-labelledby="ov-users-heading" data-testid="overview-users-section">
    <div class="flex items-center gap-1.5">
      <Icon name="threads" size={14} class="text-accent" />
      <h2 id="ov-users-heading" class="text-xs font-semibold text-fg">{i18n.t("overview.byUser.heading")}</h2>
    </div>

    {#if model.byUser.length === 0}
      <div class="rounded-md border border-dashed border-line bg-surface-2/60 px-3 py-3 text-xs text-muted" data-testid="overview-users-empty">
        <p class="font-medium text-fg">{i18n.t("overview.byUser.emptyTitle")}</p>
        <p class="mt-0.5 text-2xs text-muted">{i18n.t("overview.byUser.emptyBody")}</p>
      </div>
    {:else}
      <div class="flex flex-col gap-1.5">
        {#each model.byUser as group (group.id)}
          <div class="rounded-md border border-line bg-surface-2/40 px-2.5 py-2" data-testid="overview-user-group" data-actor={group.actor}>
            <div class="flex items-center justify-between gap-2">
              <span class="flex items-center gap-1.5 text-xs font-semibold text-fg">
                <Icon name={group.kind === "person" ? "target" : "cpu"} size={12} class="text-muted" />
                {group.actor}
              </span>
              <span class="font-mono text-[10px] text-muted tabular-nums">{group.tasks.length}</span>
            </div>
            <ul class="mt-1.5 flex flex-col gap-1">
              {#each group.tasks as task (task.id)}
                {@const meta = STATUS_META[task.status]}
                <li>
                  {#snippet row()}
                    <span class="min-w-0 flex-1 truncate text-fg" title={task.title}><bdi>{task.title}</bdi></span>
                    <span class="inline-flex shrink-0 items-center gap-1 rounded-full border px-1.5 py-0.5 text-[10px] leading-none {meta.badgeClass}">
                      <Icon name={meta.icon} size={9} />
                      <span>{i18n.t(meta.labelKey)}</span>
                    </span>
                  {/snippet}
                  {#if task.target.kind === "none"}
                    <div class="flex w-full items-center justify-between gap-2 px-1 py-0.5 text-2xs">{@render row()}</div>
                  {:else}
                    <button
                      type="button"
                      class="flex w-full items-center justify-between gap-2 rounded px-1 py-0.5 text-start text-2xs hover:bg-surface-2"
                      onclick={() => handleTarget(task.title, task.target)}
                    >
                      {@render row()}
                    </button>
                  {/if}
                </li>
              {/each}
            </ul>
          </div>
        {/each}
      </div>
    {/if}
  </section>

  <!-- 3. Epics & stories live status tree ------------------------------------>
  <section class="flex flex-col gap-2" aria-labelledby="ov-tree-heading" data-testid="overview-tree-section">
    <div class="flex items-center gap-1.5">
      <Icon name="layers" size={14} class="text-accent" />
      <h2 id="ov-tree-heading" class="text-xs font-semibold text-fg">{i18n.t("overview.tree.heading")}</h2>
    </div>

    {#if model.tree && model.tree.children.length > 0}
      <div class="rounded-lg border border-line bg-surface-2/30 p-2">
        <OverviewTree root={model.tree} onSelect={handleTreeSelect} />
      </div>
    {:else}
      <div class="rounded-md border border-dashed border-line bg-surface-2/60 px-3 py-3 text-xs text-muted" data-testid="overview-tree-empty">
        <p class="font-medium text-fg">{i18n.t("overview.tree.emptyTitle")}</p>
        <p class="mt-0.5 text-2xs text-muted">{i18n.t("overview.tree.emptyBody")}</p>
      </div>
    {/if}
  </section>

  <!-- 4. Task queue subway line map ------------------------------------------>
  <section class="flex flex-col gap-2" aria-labelledby="ov-queue-heading" data-testid="overview-queue-section">
    <div class="flex items-center gap-1.5">
      <Icon name="route" size={14} class="text-accent" />
      <h2 id="ov-queue-heading" class="text-xs font-semibold text-fg">{i18n.t("overview.queue.heading")}</h2>
    </div>
    <SubwayQueueMap map={model.subway} onSelect={handleTarget} />
  </section>

  <!-- 5. Active Spec, Design & Plan ------------------------------------------>
  <section class="flex flex-col gap-2" aria-labelledby="ov-docs-heading" data-testid="overview-docs-section">
    <div class="flex items-center gap-1.5">
      <Icon name="book" size={14} class="text-accent" />
      <h2 id="ov-docs-heading" class="text-xs font-semibold text-fg">{i18n.t("overview.docs.heading")}</h2>
    </div>

    {#if model.docs.length === 0}
      <div class="rounded-md border border-dashed border-line bg-surface-2/60 px-3 py-3 text-xs text-muted" data-testid="overview-docs-empty">
        <p class="font-medium text-fg">{i18n.t("overview.docs.emptyTitle")}</p>
        <p class="mt-0.5 text-2xs text-muted">{i18n.t("overview.docs.emptyBody")}</p>
      </div>
    {:else}
      <div class="flex flex-col gap-1.5">
        {#each model.docs as doc (doc.id)}
          {@const badge = acceptanceBadge(doc.acceptance)}
          <button
            type="button"
            class="flex items-start justify-between gap-2 rounded-md border border-line bg-surface-2/40 px-2.5 py-2 text-start transition-colors hover:border-accent/50 hover:bg-surface-2"
            onclick={() => openDocCard(doc)}
            data-testid="overview-doc-card"
            data-doc-type={doc.docType}
          >
            <div class="min-w-0 flex-1">
              <div class="flex items-center gap-1.5">
                <span class="text-[10px] font-semibold tracking-wide text-muted uppercase">{docTypeLabel(doc.docType)}</span>
                {#if doc.stale}
                  <span class="rounded bg-warn/15 px-1 py-0.5 text-[10px] font-medium text-warn">
                    {i18n.t("overview.status.stalePrefix")}
                  </span>
                {/if}
              </div>
              <p class="mt-0.5 truncate text-xs font-medium text-fg" title={doc.title}><bdi>{doc.title}</bdi></p>
              <p class="mt-0.5 truncate text-2xs text-muted" title={doc.summary}><bdi>{doc.summary}</bdi></p>
            </div>
            <span class="shrink-0 rounded-full border px-1.5 py-0.5 text-[10px] font-medium {badge.cls}">
              {i18n.t(badge.key)}
            </span>
          </button>
        {/each}
      </div>
    {/if}
  </section>
</div>
