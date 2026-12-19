<!--
  Right-Pane default "Overview" tab (D15-26):
  1. Live status from the `status-answer` flow (tammad `workflow.status_answer`): done · waiting
     & on whom · what's next · stale flags, each line with the source it was read from
  2. Current tasks grouped by person or by role
  3. Epics & stories live status tree (expand/collapse, colour + icon/label, branch rollup)
  4. Task queue subway line map (done filled, "You are here", planned, parallel branches & fan-in, RTL)
  5. Active Spec, Design & Plan documents with accepted state (opens inline in the pane)

  Updates reactively from committed DCB events (never polls) and works offline without a Tamma account.
-->
<script lang="ts">
  import { untrack } from "svelte";
  import { isolate } from "../../i18n/bidi";
  import { i18n } from "../../i18n/i18n.svelte";
  import { lawhAccess } from "../../lawh/access.svelte";
  import {
    buildOverviewModel,
    formatDocumentBody,
    overviewStatusFingerprint,
    STATUS_META,
    type OverviewDocItem,
    type OverviewNodeTarget,
    type OverviewStatusLine,
    type OverviewTreeNode,
    type SourceLink,
  } from "../../overview/model";
  import { localizeSourceName, parseSourceLink, statusLinesFromAnswer, type ParsedLink } from "../../overview/status-answer";
  import { statusAnswers } from "../../overview/status-answer.svelte";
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

  // -- Status: the `status-answer` flow's sourced claims --------------------------
  const projectId = $derived(model.project?.id ?? null);
  const fingerprint = $derived(projectId ? overviewStatusFingerprint(daemon.state, daemon.approvals, projectId) : null);
  const statusEntry = $derived(statusAnswers.get(projectId));
  const lines = $derived(statusEntry?.answer ? statusLinesFromAnswer(statusEntry.answer, (k, p) => i18n.t(k, p)) : null);
  /** Re-asks this long after the project's records stop changing (a run streams many events). */
  const RECHECK_DELAY_MS = 1500;

  const connected = $derived(daemon.connection.phase === "connected");

  $effect(() => {
    const pid = projectId;
    const fp = fingerprint;
    // Nothing to ask before Tamma answers; connecting runs this again.
    if (!pid || fp === null || !connected) return;
    const call = (op: Parameters<typeof daemon.call>[0]) => daemon.call(op);
    const entry = untrack(() => statusAnswers.get(pid));
    // No good answer yet, a failed last ask, or one gone stale while the Overview was closed:
    // ask at once.
    if (!entry || entry.fingerprint === null || untrack(() => statusAnswers.isStale(pid))) {
      if (!entry?.loading) untrack(() => void statusAnswers.refresh(pid, call, fp));
      return;
    }
    if (entry.fingerprint === fp) return;
    // Later changes wait for the records to settle (a run streams many events).
    const timer = setTimeout(() => untrack(() => void statusAnswers.refreshIfChanged(pid, fp, call)), RECHECK_DELAY_MS);
    return () => clearTimeout(timer);
  });

  function recheck(): void {
    if (projectId && connected) void statusAnswers.refresh(projectId, (op) => daemon.call(op), fingerprint);
  }

  const errorText = $derived.by(() => {
    const error = statusEntry?.error;
    if (!error) return null;
    if (error.kind === "incomplete") return i18n.t("overview.status.incomplete");
    if (error.kind === "invalid") return i18n.t("overview.status.invalid");
    return i18n.t("overview.status.error", { error: isolate(error.message) });
  });

  const checkedLabel = $derived.by(() => {
    const answer = statusEntry?.answer;
    if (!answer) return null;
    const time = answer.answeredAt === null ? "" : new Date(answer.answeredAt).toLocaleTimeString(i18n.locale, { hour: "2-digit", minute: "2-digit" });
    const t = (k: Parameters<typeof i18n.t>[0], p?: Parameters<typeof i18n.t>[1]) => i18n.t(k, p);
    const sources = answer.sourcesChecked.map((name) => localizeSourceName(name, t)).join(i18n.locale === "ar" ? "، " : ", ");
    return i18n.t("overview.status.checkedAt", { time: isolate(time), sources: isolate(sources) });
  });

  let groupBy = $state<"person" | "role">("person");
  const groups = $derived(groupBy === "person" ? model.byUser : model.byRole);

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

  function openRun(workflowId: string): void {
    const sub = daemon.state.subThreads.find((s) => s.workflowId === workflowId);
    if (sub) openSubThread(sub.id);
    else ui.openView("activity");
  }

  function openParsedLink(link: ParsedLink): boolean {
    if (link.kind === "run") {
      openRun(link.workflowId);
      return true;
    }
    if (link.kind === "inbox") {
      ui.openView("inbox");
      return true;
    }
    if (link.kind === "url") {
      void openExternal(link.url).catch(() => {});
      return true;
    }
    return false;
  }

  function openSource(source: SourceLink): void {
    // A status-answer line opens the very source it was read from.
    if (source.link && openParsedLink(parseSourceLink(source.link))) return;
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
      openRun(source.id);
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
    if (source.link) return parseSourceLink(source.link).kind !== "none";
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
    lines !== null &&
      (lines.done.length > 0 || lines.waiting.length > 0 || lines.next.length > 0 || lines.other.length > 0 || lines.staleFlags.length > 0),
  );

  const statusGroups = $derived(
    lines
      ? [
          { id: "waiting", items: lines.waiting, heading: i18n.t("overview.status.waitingHeading"), icon: "clock" as const, cls: "text-warn", text: "text-fg" },
          { id: "next", items: lines.next, heading: i18n.t("overview.status.nextHeading"), icon: "arrowRight" as const, cls: "text-accent", text: "text-fg" },
          { id: "done", items: lines.done, heading: i18n.t("overview.status.doneHeading"), icon: "checkCircle" as const, cls: "text-ok", text: "text-muted" },
          { id: "other", items: lines.other, heading: i18n.t("overview.status.otherHeading"), icon: "info" as const, cls: "text-muted", text: "text-muted" },
        ].filter((g) => g.items.length > 0)
      : [],
  );

  function waitingLabel(item: OverviewStatusLine): string | null {
    if (!item.waitingOn) return null;
    return item.waitingOn === i18n.t("overview.actor.you")
      ? i18n.t("overview.status.waitingOnYou")
      : i18n.t("overview.status.waitingOn", { who: isolate(item.waitingOn) });
  }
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
          <h3 dir="auto" class="mt-1 truncate text-xs font-semibold text-fg rtl:text-right" title={isolate(selectedDoc.title)}>{selectedDoc.title}</h3>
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

  {#snippet sourceButton(source: SourceLink)}
    {#if sourceActionable(source)}
      <button
        type="button"
        class="shrink-0 font-mono text-[10px] text-accent underline-offset-2 hover:underline"
        onclick={() => openSource(source)}
        title={source.link ? isolate(source.link) : undefined}
        data-testid="overview-source-link"
      >
        <bdi>{source.label}</bdi>
      </button>
    {:else}
      <span class="shrink-0 font-mono text-[10px] text-muted" data-testid="overview-source-label"><bdi>{source.label}</bdi></span>
    {/if}
  {/snippet}

  <!-- 1. Status (the status-answer flow's reconciled, sourced claims) -------->
  <section class="flex flex-col gap-2" aria-labelledby="ov-status-heading" aria-busy={statusEntry?.loading ?? false} data-testid="overview-status-section">
    <div class="flex items-center justify-between gap-2">
      <div class="flex min-w-0 items-center gap-1.5">
        <Icon name="activity" size={14} class="shrink-0 text-accent" />
        <h2 id="ov-status-heading" class="text-xs font-semibold text-fg">{i18n.t("overview.status.heading")}</h2>
      </div>
      <button
        type="button"
        class="icon-btn !size-6 shrink-0"
        aria-label={i18n.t("overview.status.refresh")}
        title={i18n.t("overview.status.refresh")}
        disabled={!projectId || !connected || statusEntry?.loading}
        onclick={recheck}
        data-testid="overview-status-refresh"
      >
        <Icon name="refresh" size={12} class={statusEntry?.loading ? "animate-spin motion-reduce:animate-none" : ""} />
      </button>
    </div>

    {#if statusEntry?.answer}
      <p class="flex flex-wrap items-center gap-x-1.5 text-[10px] text-muted" data-testid="overview-status-provenance">
        <span>{checkedLabel}</span>
        {#if statusEntry.answer.link}
          <button
            type="button"
            class="text-accent underline-offset-2 hover:underline"
            onclick={() => openParsedLink(parseSourceLink(statusEntry!.answer!.link))}
            data-testid="overview-status-run-link"
          >
            {i18n.t("overview.status.openRun")}
          </button>
        {/if}
      </p>
      {#if statusEntry.answer.sourcesUnread.length > 0}
        <p class="text-[10px] text-warn" data-testid="overview-status-unread">
          {i18n.t("overview.status.unread", {
            sources: isolate(statusEntry.answer.sourcesUnread.map((name) => localizeSourceName(name, (k, p) => i18n.t(k, p))).join(i18n.locale === "ar" ? "، " : ", ")),
          })}
        </p>
      {/if}
      {#each statusEntry.answer.notes as note (note)}
        <p dir="auto" class="text-[10px] text-muted rtl:text-right" data-testid="overview-status-note">{note}</p>
      {/each}
    {/if}

    {#if statusEntry?.error}
      <div class="flex items-center justify-between gap-2 rounded-md border border-danger/40 bg-danger/10 px-2.5 py-1.5 text-2xs text-danger" role="alert" data-testid="overview-status-error">
        <span class="min-w-0">{errorText}</span>
        <span class="flex shrink-0 items-center gap-1.5">
          {#if statusEntry.error.kind === "incomplete" && statusEntry.error.workflowId}
            {@const failedRun = statusEntry.error.workflowId}
            <button type="button" class="underline-offset-2 hover:underline" onclick={() => openRun(failedRun)} data-testid="overview-status-failed-run">
              {i18n.t("overview.status.openFailedRun")}
            </button>
          {/if}
          <button type="button" class="btn btn-sm" disabled={!connected} onclick={recheck}>{i18n.t("overview.status.refresh")}</button>
        </span>
      </div>
    {/if}

    {#if lines && lines.staleFlags.length > 0}
      <div class="flex flex-col gap-1" data-testid="overview-stale-flags">
        {#each lines.staleFlags as flag (flag.id)}
          <div class="flex flex-col gap-0.5 rounded-md border border-warn/40 bg-warn/10 px-2.5 py-1.5 text-2xs text-warn">
            <div class="flex items-start justify-between gap-2">
              <span class="flex min-w-0 items-start gap-1.5">
                <Icon name="alert" size={12} class="mt-0.5 shrink-0" />
                <span class="min-w-0 font-medium">
                  <span>{i18n.t("overview.status.stalePrefix")}:</span>
                  <p dir="auto" class="break-words rtl:text-right">{flag.text}</p>
                </span>
              </span>
              {@render sourceButton(flag.source)}
            </div>
            {#if flag.staleNote || (flag.live && flag.live.kind !== "none")}
              <div class="flex items-center justify-between gap-2 ps-[18px] text-[10px] text-muted">
                <p dir="auto" class="min-w-0 break-words rtl:text-right">{flag.staleNote ?? ""}</p>
                {#if flag.live && flag.live.kind !== "none"}
                  <button
                    type="button"
                    class="shrink-0 text-accent underline-offset-2 hover:underline"
                    onclick={() => flag.live && openParsedLink(flag.live)}
                    data-testid="overview-stale-live-link"
                  >
                    {i18n.t("overview.status.liveSource")}
                  </button>
                {/if}
              </div>
            {/if}
          </div>
        {/each}
      </div>
    {/if}

    {#if !lines && statusEntry?.loading}
      <div class="rounded-md border border-dashed border-line bg-surface-2/60 px-3 py-3 text-xs text-muted" data-testid="overview-status-checking">
        {i18n.t("overview.status.checking")}
      </div>
    {:else if !hasAnyStatus && !statusEntry?.error}
      <div class="rounded-md border border-dashed border-line bg-surface-2/60 px-3 py-3 text-xs text-muted" data-testid="overview-status-empty">
        <p class="font-medium text-fg">{i18n.t("overview.status.emptyTitle")}</p>
        <p class="mt-0.5 text-2xs text-muted">{i18n.t("overview.status.emptyBody")}</p>
      </div>
    {:else if statusGroups.length > 0}
      <div class="flex flex-col gap-2 rounded-lg border border-line bg-surface-2/50 p-2.5 text-xs">
        {#each statusGroups as group (group.id)}
          <div data-testid="overview-status-{group.id}">
            <p class="mb-1 flex items-center gap-1 text-[11px] font-semibold {group.cls}">
              <Icon name={group.icon} size={11} class={group.icon === "arrowRight" ? "rtl:-scale-x-100" : ""} />{group.heading}
            </p>
            <ul class="flex flex-col gap-1">
              {#each group.items as item (item.id)}
                {@const waiting = waitingLabel(item)}
                <li class="flex items-start justify-between gap-2 text-2xs" data-testid="overview-status-line">
                  <div class="flex min-w-0 flex-1 flex-col items-start gap-0.5 {group.text}">
                    <!-- Each statement is its own bidi paragraph: an English line keeps its order when it wraps in Arabic. -->
                    <p dir="auto" class="w-full break-words rtl:text-right" data-testid="overview-status-text">{item.text}</p>
                    {#if waiting}
                      <span class="rounded bg-warn/15 px-1 py-0.5 text-[10px] font-medium whitespace-nowrap text-warn">{waiting}</span>
                    {/if}
                  </div>
                  {@render sourceButton(item.source)}
                </li>
              {/each}
            </ul>
          </div>
        {/each}
      </div>
    {/if}
  </section>

  <!-- 2. Current tasks, by person or by role --------------------------------->
  <section class="flex flex-col gap-2" aria-labelledby="ov-users-heading" data-testid="overview-users-section">
    <div class="flex flex-wrap items-center justify-between gap-2">
      <div class="flex shrink-0 items-center gap-1.5">
        <Icon name="threads" size={14} class="shrink-0 text-accent" />
        <h2 id="ov-users-heading" class="text-xs font-semibold whitespace-nowrap text-fg">{i18n.t("overview.byUser.heading")}</h2>
      </div>
      <div class="seg shrink-0" role="radiogroup" aria-label={i18n.t("overview.byUser.groupBy")} data-testid="overview-group-by">
        <button type="button" role="radio" aria-checked={groupBy === "person"} onclick={() => (groupBy = "person")} data-testid="overview-group-by-person">
          {i18n.t("overview.byUser.byPerson")}
        </button>
        <button type="button" role="radio" aria-checked={groupBy === "role"} onclick={() => (groupBy = "role")} data-testid="overview-group-by-role">
          {i18n.t("overview.byUser.byRole")}
        </button>
      </div>
    </div>

    {#if groups.length === 0}
      <div class="rounded-md border border-dashed border-line bg-surface-2/60 px-3 py-3 text-xs text-muted" data-testid="overview-users-empty">
        <p class="font-medium text-fg">{i18n.t("overview.byUser.emptyTitle")}</p>
        <p class="mt-0.5 text-2xs text-muted">{i18n.t("overview.byUser.emptyBody")}</p>
      </div>
    {:else}
      <div class="flex flex-col gap-1.5">
        {#each groups as group (group.id)}
          <div class="rounded-md border border-line bg-surface-2/40 px-2.5 py-2" data-testid="overview-user-group" data-group-by={groupBy} data-actor={group.actor}>
            <div class="flex items-center justify-between gap-2">
              <span class="flex min-w-0 items-center gap-1.5 text-xs font-semibold text-fg">
                <Icon name={group.kind === "person" ? "target" : "cpu"} size={12} class="shrink-0 text-muted" />
                <span dir="auto" class="truncate rtl:text-right" title={isolate(group.actor)}>{group.actor}</span>
              </span>
              <span class="font-mono text-[10px] text-muted tabular-nums">{group.tasks.length}</span>
            </div>
            <ul class="mt-1.5 flex flex-col gap-1">
              {#each group.tasks as task (task.id)}
                {@const meta = STATUS_META[task.status]}
                <li>
                  {#snippet row()}
                    <span dir="auto" class="min-w-0 flex-1 truncate text-fg rtl:text-right" title={isolate(task.title)}>{task.title}</span>
                    {#if task.tag}
                      <span dir="auto" class="shrink-0 text-[10px] text-muted" data-testid="overview-task-tag">{task.tag}</span>
                    {/if}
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
              <p dir="auto" class="mt-0.5 truncate text-xs font-medium text-fg rtl:text-right" title={isolate(doc.title)}>{doc.title}</p>
              <p dir="auto" class="mt-0.5 truncate text-2xs text-muted rtl:text-right" title={isolate(doc.summary)}>{doc.summary}</p>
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
