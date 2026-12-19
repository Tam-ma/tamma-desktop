<!--
  Collapsible Right Pane (⌘⇧B): Lawh Decisions · Browser · Simulator · Diff/PR.
  Decisions exist only for people signed in with a Tamma account: the page is the hosted Lawh
  copy (signed content URL on the hosted content origin), with "Open in browser", the sync
  state (on hosted Lawh, or saved here until online) and in-app comments.
  Auto-open (persisted) slides it in on new attention; every tab offers
  "Open Externally ↗" through the native broker (validated host-side against the browser allowlist).
-->
<script lang="ts">
  import { plainText } from "../../text-entry";
  import { openExternal } from "../../shell/open-external";
  import { Tabs } from "bits-ui";
  import type { DiffFile, DiffLine, ExternalTarget } from "../../ipc/types";
  import { daemon } from "../../stores/daemon.svelte";
  import type { RightTab } from "../../stores/reducer";
  import { isRightTabEnabled, PREVIEW_STORAGE_KEY, ui, type DevicePreset } from "../../stores/ui.svelte";
  import ApprovalCard from "../canvas/ApprovalCard.svelte";
  import PendingChatQuestions from "../canvas/PendingChatQuestions.svelte";
  import StartProposalCard from "../canvas/StartProposalCard.svelte";
  import DecisionCard from "../lawh/DecisionCard.svelte";
  import SecretRequestCard from "./SecretRequestCard.svelte";
  import LawhFrame from "../lawh/LawhFrame.svelte";
  import { paneDecisions } from "../../lawh/pane-decisions";
  import { lawhAccess } from "../../lawh/access.svelte";
  import { hostedLawh, syncChip } from "../../lawh/hosted.svelte";
  import { i18n } from "../../i18n/i18n.svelte";
  import CheckpointsPanel from "./CheckpointsPanel.svelte";
  import OverviewTab from "./OverviewTab.svelte";
  import PrPanel from "./PrPanel.svelte";
  import Icon, { type IconName } from "../primitives/Icon.svelte";
  import VirtualStream from "../primitives/VirtualStream.svelte";

  const TABS = $derived<{ id: RightTab; label: string; short: string; icon: IconName }[]>([
    { id: "overview", label: i18n.t("right.tab.overview"), short: i18n.t("right.tab.overview"), icon: "activity" },
    { id: "lawh", label: i18n.t("right.tab.decisions"), short: i18n.t("right.tab.decisions"), icon: "vote" },
    { id: "browser", label: i18n.t("right.tab.browser"), short: i18n.t("right.tab.browser"), icon: "globe" },
    { id: "simulator", label: i18n.t("right.tab.simulator"), short: i18n.t("right.tab.simulatorShort"), icon: "smartphone" },
    { id: "diff", label: i18n.t("right.tab.diff"), short: i18n.t("right.tab.diffShort"), icon: "fileDiff" },
  ]);
  const visibleTabs = $derived(TABS.filter((tab) => isRightTabEnabled(tab.id, i18n.experimental, ui.showDiffPrTab)));
  const tabGridCols = $derived(
    visibleTabs.length >= 5
      ? "grid-cols-5"
      : visibleTabs.length === 4
        ? "grid-cols-4"
        : visibleTabs.length === 3
          ? "grid-cols-3"
          : visibleTabs.length === 2
            ? "grid-cols-2"
            : "grid-cols-1",
  );
  const DEVICES: { id: DevicePreset; label: string; icon: IconName; w: string }[] = [
    { id: "desktop", label: "Desktop", icon: "monitor", w: "100%" },
    { id: "tablet", label: "Tablet", icon: "tablet", w: "768px" },
    { id: "phone", label: "Phone", icon: "smartphone", w: "390px" },
  ];

  let externalError = $state<string | null>(null);

  // -- Lawh -------------------------------------------------------------------
  $effect(() => {
    // Overview (the default tab) shows decisions and tasks too, so it loads them as well,
    // with or without Lawh: local task decisions open there when the Lawh tab is off.
    if (daemon.connection.phase === "connected" && (ui.rightTab === "lawh" || ui.rightTab === "overview")) {
      void daemon.refreshDecisions().catch(() => {});
      void daemon.refreshTasks().catch(() => {});
    }
  });
  /** Secret cards for this project (or not tied to one). */
  const projectSecrets = $derived(
    [...daemon.secretRequests, ...daemon.failedSecretRequests].filter(
      (r) => !r.projectId || r.projectId === daemon.state.activeProjectId,
    ),
  );
  const projectDecisions = $derived(paneDecisions(daemon.state.decisions, daemon.state.activeProjectId, ui.focusDecision));
  /** The Lawh page behind the top card (task gates have none). */
  const topPage = $derived.by(() => {
    const d = projectDecisions[0];
    return d && d.pageId && d.source !== "task" && !d.id.startsWith("task-") ? { pageId: d.pageId, workspace: d.workspace } : null;
  });
  $effect(() => {
    if (daemon.connection.phase !== "connected" || ui.rightTab !== "lawh" || !lawhAccess.on) return;
    void hostedLawh.refreshStatus();
    const page = topPage;
    if (page) void hostedLawh.view(page.pageId, page.workspace);
  });
  const hostedView = $derived(topPage ? (hostedLawh.views[topPage.pageId] ?? null) : null);
  const chip = $derived(syncChip(hostedView, hostedLawh.status));
  const CHIP_TONE = { ok: "border-ok/40 bg-ok/10 text-ok", warn: "border-warn/40 bg-warn/10 text-warn", danger: "border-danger/40 bg-danger/10 text-danger", muted: "text-muted" } as const;
  let commentDraft = $state("");
  let commentBusy = $state(false);
  let commentNote = $state<string | null>(null);
  async function postComment(e: SubmitEvent): Promise<void> {
    e.preventDefault();
    const page = topPage;
    const body = commentDraft.trim();
    if (!page || !body || commentBusy) return;
    commentBusy = true;
    commentNote = null;
    if (await hostedLawh.comment(page.pageId, body, page.workspace)) {
      commentDraft = "";
      commentNote = i18n.t("lawh.commentSaved");
    }
    commentBusy = false;
  }
  const projectApprovals = $derived(
    daemon.approvals
      .slice()
      .sort((a, b) => Number(b.projectId === daemon.state.activeProjectId) - Number(a.projectId === daemon.state.activeProjectId)),
  );
  // Starts waiting for "Approve and start" (the active project's first): the same card as in
  // the thread, so the pane never says nothing is waiting while one does.
  const pendingStarts = $derived(
    Object.values(daemon.state.threads)
      .flatMap((thread) => thread.flatMap((item) => (item.kind === "activity" && item.proposalId ? [{ item, proposalId: item.proposalId }] : [])))
      .sort((a, b) => Number(b.item.projectId === daemon.state.activeProjectId) - Number(a.item.projectId === daemon.state.activeProjectId)),
  );
  const pendingLawhCount = $derived(daemon.pendingCount + projectSecrets.length + pendingStarts.length);
  // The focused card sorts first, but the pane keeps its scroll position (the browser anchors
  // it to the cards in view), so bring the card into view each time a decision is asked for.
  // The refs are reactive so a request made before its card renders scrolls once it appears.
  const decisionCards = $state<Record<string, HTMLElement | null>>({});
  let revealed = "";
  $effect(() => {
    const request = `${ui.focusDecisionRequest}:${ui.focusDecision}`;
    const card = ui.focusDecision ? decisionCards[ui.focusDecision] : null;
    if (!card || request === revealed) return;
    revealed = request;
    card.scrollIntoView({ block: "nearest" });
  });

  // -- Browser (persisted URL + device across sessions) -----------------------
  function loadPreview(): { url: string; device: DevicePreset } {
    try {
      const raw = JSON.parse(localStorage.getItem(PREVIEW_STORAGE_KEY) ?? "null") as unknown;
      if (raw && typeof raw === "object") {
        const r = raw as Record<string, unknown>;
        const device = DEVICES.some((d) => d.id === r["device"]) ? (r["device"] as DevicePreset) : "desktop";
        return { url: typeof r["url"] === "string" ? r["url"] : "", device };
      }
    } catch {
      /* storage unavailable or corrupt: fall back to defaults */
    }
    return { url: "", device: "desktop" };
  }
  const saved = loadPreview();
  let browserUrl = $state(saved.url);
  let device = $state<DevicePreset>(saved.device);
  let urlDraft = $state(saved.url);
  $effect(() => {
    if (!i18n.browserEnabled) return;
    const payload = JSON.stringify({ url: browserUrl, device });
    try {
      localStorage.setItem(PREVIEW_STORAGE_KEY, payload);
    } catch {
      /* best effort */
    }
  });
  // A running dev server becomes the default URL when the user hasn't typed one.
  $effect(() => {
    const p = daemon.state.preview;
    if (p && !browserUrl) {
      browserUrl = p.url;
      urlDraft = p.url;
    }
  });
  /** Mirror of the host-side rule so the button state is honest before the round trip. */
  function openable(raw: string): boolean {
    try {
      const u = new URL(raw);
      if (u.username || u.password) return false;
      return u.protocol === "https:" || (u.protocol === "http:" && ["localhost", "127.0.0.1", "[::1]"].includes(u.hostname));
    } catch {
      return false;
    }
  }
  function commitUrl(e: SubmitEvent): void {
    e.preventDefault();
    let v = urlDraft.trim();
    if (v && !/^[a-z]+:\/\//i.test(v)) v = /^(localhost|127\.0\.0\.1)(:|\/|$)/.test(v) ? `http://${v}` : `https://${v}`;
    urlDraft = v;
    browserUrl = v;
  }
  const deviceWidth = $derived(DEVICES.find((d) => d.id === device)?.w ?? "100%");

  // -- Diff sub-views: turn diff (projected) · checkpoints (paged) · PR ------
  let diffView = $state<"turn" | "checkpoints" | "pr">("turn");
  $effect(() => {
    ui.focusCheckpointRequest;
    if (ui.focusCheckpoint) diffView = "checkpoints";
  });
  /** owner/name from a GitHub-style PR link; null when the link names no repo. */
  function repoOf(url: string | undefined): string | null {
    const m = /^https:\/\/[^/]+\/([A-Za-z0-9_.-]+)\/([A-Za-z0-9_.-]+)(?:\/|$)/.exec(url ?? "");
    return m ? `${m[1]}/${m[2]}` : null;
  }

  // -- Diff (flattened + virtualized; rows keyed by line id) -------------------
  type DiffRow = { id: string; kind: "file"; file: DiffFile } | { id: string; kind: "line"; line: DiffLine };
  let fileFilter = $state<string | null>(null);
  const diff = $derived(daemon.activeDiff);
  $effect(() => {
    if (diff && fileFilter && !diff.files.some((f) => f.path === fileFilter)) fileFilter = null;
  });
  const diffRows = $derived.by((): DiffRow[] => {
    if (!diff) return [];
    const out: DiffRow[] = [];
    for (const f of diff.files) {
      if (fileFilter && f.path !== fileFilter) continue;
      out.push({ id: `file:${diff.id}:${f.path}`, kind: "file", file: f });
      for (const l of f.lines) out.push({ id: `${diff.id}:${l.id}`, kind: "line", line: l });
    }
    return out;
  });
  const totals = $derived(diff ? diff.files.reduce((t, f) => ({ add: t.add + f.additions, del: t.del + f.deletions }), { add: 0, del: 0 }) : null);
  const pr = $derived(daemon.activeProject?.pr ?? null);
  const FILE_STATUS: Record<DiffFile["status"], string> = { added: "A", modified: "M", deleted: "D", renamed: "R" };

  /** What "Open Externally ↗" opens for each tab (null = nothing to open yet). */
  const externalTarget = $derived.by((): ExternalTarget | null => {
    switch (ui.rightTab) {
      case "overview":
        return null;
      case "lawh": {
        const d = projectDecisions[0];
        return d ? { kind: "url", url: d.url } : null;
      }
      case "browser":
        return openable(browserUrl) ? { kind: "url", url: browserUrl } : null;
      case "simulator":
        return daemon.state.simulator?.platform === "ios" ? { kind: "simulator" } : null;
      case "diff":
        return pr ? { kind: "url", url: pr.url } : null;
    }
  });

  /** The hosted bar has its own "Open in browser": the toolbar button steps aside for it. */
  const hostedBar = $derived(ui.rightTab === "lawh" && lawhAccess.on && hostedLawh.status?.configured === true);

  async function openExternally(): Promise<void> {
    const target = externalTarget;
    if (!target) return;
    externalError = null;
    try {
      if (target.kind === "url") await openExternal(target.url);
      else await daemon.request("open_externally", { target });
    } catch (e) {
      externalError = e instanceof Error ? e.message : String(e);
    }
  }
</script>

{#snippet diffRow(r: DiffRow)}
  {#if r.kind === "file"}
    <div class="flex h-8 items-center gap-2 border-y border-line bg-surface-2 px-3 font-sans text-xs">
      <span class="w-4 text-center font-mono text-2xs font-bold text-muted">{FILE_STATUS[r.file.status]}</span>
      <span class="min-w-0 flex-1 truncate font-mono font-medium" title={r.file.path}>{r.file.path}</span>
      <span class="text-ok">+{r.file.additions}</span><span class="text-danger">−{r.file.deletions}</span>
    </div>
  {:else if r.line.kind === "hunk"}
    <div class="truncate bg-info/10 px-3 py-0.5 text-info">{r.line.text}</div>
  {:else}
    <div class="flex {r.line.kind === 'add' ? 'bg-ok/10' : r.line.kind === 'del' ? 'bg-danger/10' : ''}">
      <span class="w-9 shrink-0 pr-1 text-right text-faint select-none">{r.line.oldNo ?? ""}</span>
      <span class="w-9 shrink-0 pr-1 text-right text-faint select-none">{r.line.newNo ?? ""}</span>
      <span class="w-4 shrink-0 text-center select-none {r.line.kind === 'add' ? 'text-ok' : r.line.kind === 'del' ? 'text-danger' : 'text-faint'}">{r.line.kind === "add" ? "+" : r.line.kind === "del" ? "−" : ""}</span>
      <span class="min-w-0 flex-1 pr-3 break-all whitespace-pre-wrap">{r.line.text}</span>
    </div>
  {/if}
{/snippet}

<aside class="flex h-full min-h-0 flex-col bg-surface" aria-label={i18n.browserEnabled || i18n.simulatorEnabled ? i18n.t("right.paneLabelPreview") : i18n.t("right.paneLabel")} data-testid="right-pane">
  <Tabs.Root value={ui.rightTab} onValueChange={(v) => ui.setRightTab(v as RightTab)} class="flex min-h-0 flex-1 flex-col">
    <Tabs.List class="grid h-11 shrink-0 {tabGridCols} gap-1 border-b border-line px-1.5 py-1.5">
      {#each visibleTabs as tab (tab.id)}
        <Tabs.Trigger
          value={tab.id}
          aria-label={tab.label}
          title={tab.label}
          class="relative flex min-w-0 items-center justify-center gap-1.5 rounded-md px-1.5 text-xs font-medium text-muted transition-colors hover:bg-surface-2 hover:text-fg data-[state=active]:bg-raised data-[state=active]:text-fg"
        >
          <Icon name={tab.icon} size={15} />
          <span class="truncate">{tab.short}</span>
          {#if tab.id === "lawh" && pendingLawhCount > 0}
            <span class="rounded-full bg-accent/15 px-1.5 font-mono text-2xs font-semibold text-accent tabular-nums" aria-hidden="true" data-testid="right-tab-lawh-count">{pendingLawhCount}</span>
          {/if}
          {#if ui.attentionBadges[tab.id]}<span class="absolute top-1 right-1 size-1.5 rounded-full bg-accent" aria-label="new"></span>{/if}
        </Tabs.Trigger>
      {/each}
    </Tabs.List>

    <div class="flex h-10 shrink-0 items-center gap-2 border-b border-line px-3 text-xs text-muted">
      <label class="flex cursor-pointer items-center gap-2" title="Open this panel automatically when Tamma needs your attention">
        <button
          type="button"
          role="switch"
          aria-checked={ui.autoOpen}
          aria-label="Auto-open"
          class="relative inline-flex h-4 w-7 shrink-0 items-center rounded-full transition-colors {ui.autoOpen ? 'bg-accent' : 'bg-raised ring-1 ring-border'}"
          onclick={() => ui.setAutoOpen(!ui.autoOpen)}
        >
          <span class="block size-3 rounded-full {ui.autoOpen ? 'bg-on-accent' : 'bg-fg'} shadow transition-transform {ui.autoOpen ? 'translate-x-3.5' : 'translate-x-0.5'}"></span>
        </button>
        Auto-open
      </label>
      {#if !hostedBar && ui.rightTab !== "overview"}
        <button type="button" class="btn btn-sm ml-auto" disabled={!externalTarget} onclick={() => void openExternally()} title={externalTarget ? (externalTarget.kind === "simulator" ? "Open in Simulator.app" : "Open in the system browser") : "Nothing to open for this tab yet"} data-testid="right-open-externally">
          Open Externally ↗
        </button>
      {/if}
    </div>
    {#if externalError}<p class="border-b border-line bg-danger/10 px-3 py-1.5 text-xs text-danger" role="alert">{externalError}</p>{/if}

    <!-- Overview (default tab; always available, works offline) ------------->
    <Tabs.Content value="overview" class="min-h-0 flex-1 overflow-y-auto p-3">
      <OverviewTab />
    </Tabs.Content>

    <!-- Lawh (signed in with a Tamma account only) -------------------------->
    {#if lawhAccess.on}
    <Tabs.Content value="lawh" class="min-h-0 flex-1 overflow-y-auto p-3">
      <div class="flex flex-col gap-3">
        <div class="flex flex-wrap items-center gap-2" data-testid="lawh-hosted-bar">
          <span class="chip !h-6 gap-1.5 text-2xs {CHIP_TONE[chip.tone]}" data-testid="lawh-sync-state" data-state={hostedView?.state ?? (hostedLawh.status?.configured ? "checking" : "local")}>
            <Icon name={chip.tone === "ok" ? "globe" : chip.tone === "danger" ? "shield" : chip.tone === "warn" ? "clock" : "monitor"} size={12} />{i18n.t(chip.key, { count: chip.count })}
          </span>
          {#if hostedLawh.status?.configured}
            {#if chip.tone === "warn"}
              <button type="button" class="btn btn-sm btn-ghost" onclick={() => void hostedLawh.syncNow()} data-testid="lawh-sync-now"><Icon name="refresh" size={12} />{i18n.t("lawh.syncNow")}</button>
            {/if}
            <button type="button" class="btn btn-sm ml-auto" onclick={() => void hostedLawh.openInBrowser(topPage?.pageId)} data-testid="lawh-open-browser"><Icon name="external" size={12} />{i18n.t("lawh.openInBrowser")}</button>
          {/if}
        </div>
        {#if hostedLawh.error}<p class="text-xs text-danger" role="alert" data-testid="lawh-hosted-error">{hostedLawh.error}</p>{/if}
        {#if pendingStarts.length}
          <section class="flex flex-col gap-2" aria-label={i18n.t("right.startsHeading")} data-testid="right-pane-starts">
            {#each pendingStarts as start (start.item.projectId + "/" + start.proposalId)}
              <StartProposalCard item={start.item} proposalId={start.proposalId} />
            {/each}
          </section>
        {/if}
        <PendingChatQuestions />
        {#if projectApprovals.length}
          <section class="flex flex-col gap-2" aria-label={i18n.t("reading.approvalsHeading")} data-testid="right-pane-approvals">
            {#each projectApprovals as approval (approval.turnId + "/" + approval.requestId)}
              {@const proj = daemon.state.projects.find((p) => p.id === approval.projectId) ?? null}
              <ApprovalCard
                {approval}
                now={daemon.approvalTime}
                projectName={proj?.name ?? null}
                projectRoot={proj?.repoPath ?? null}
                projectId={approval.projectId || null}
                onResolved={() => {
                  daemon.approvals = daemon.approvals.filter(
                    (a) => a.turnId !== approval.turnId || a.requestId !== approval.requestId,
                  );
                }}
              />
            {/each}
          </section>
        {/if}
        {#if projectDecisions[0]}
          {@const top = projectDecisions[0]}
          {#if hostedView?.contentUrl}
            <LawhFrame contentUrl={hostedView.contentUrl} origin={hostedView.contentOrigin} title={top.title} height="12rem" />
          {:else if top.contentUrl || (top.source !== "task" && !top.id.startsWith("task-") && !top.documentBody && !top.documentId)}
            <LawhFrame contentUrl={top.contentUrl} title={top.title} height="14rem" />
          {/if}
        {/if}
        {#each projectSecrets as r (r.id)}
          <SecretRequestCard request={r} />
        {/each}
        {#if projectDecisions.length}
          {#each projectDecisions as d (d.id)}
            <div bind:this={decisionCards[d.id]}><DecisionCard decision={d} compact highlighted={ui.focusDecision === d.id} /></div>
          {/each}
        {:else if !pendingLawhCount}
          <div class="flex flex-col items-center gap-2 py-10 text-center text-xs text-muted">
            <Icon name="vote" size={26} class="text-faint" />
            {i18n.t("right.lawhEmpty")}
          </div>
        {/if}
        <!-- Comments sit below the cards, so a card and its sticky footer never start below the fold. -->
        {#if topPage}
          <form class="flex flex-col gap-1.5 border-t border-line pt-3" onsubmit={(e) => void postComment(e)} data-testid="lawh-comment-form">
            <label class="text-2xs font-medium text-muted" for="lawh-comment">{i18n.t("lawh.commentLabel")}</label>
            <textarea {...plainText} id="lawh-comment" rows="2" maxlength="4000" class="min-h-14 w-full resize-y rounded-control border border-border bg-bg px-2.5 py-1.5 text-xs outline-none placeholder:text-faint focus:border-accent" placeholder={i18n.t("lawh.commentPlaceholder")} bind:value={commentDraft}></textarea>
            <div class="flex items-center gap-2">
              {#if commentNote}<span class="text-2xs text-ok" role="status">{commentNote}</span>{/if}
              <button type="submit" class="btn btn-sm ml-auto" disabled={!commentDraft.trim() || commentBusy} data-testid="lawh-comment-send"><Icon name="message" size={12} />{i18n.t("lawh.commentSend")}</button>
            </div>
          </form>
        {/if}
        {#if daemon.state.decisions.length || daemon.pendingCount}
          <button type="button" class="btn btn-sm btn-ghost self-center" onclick={() => ui.openView("inbox")}><Icon name="inbox" size={13} />All decisions in Reading Room</button>
        {/if}
      </div>
    </Tabs.Content>
    {/if}

    <!-- Browser ------------------------------------------------------------->
    {#if i18n.browserEnabled}
    <Tabs.Content value="browser" class="flex min-h-0 flex-1 flex-col">
      <form class="flex shrink-0 items-center gap-1.5 border-b border-line p-2" onsubmit={commitUrl}>
        <div class="flex h-8 min-w-0 flex-1 items-center gap-1.5 rounded-control border border-border bg-bg px-2 transition-colors hover:border-border-strong focus-within:border-accent">
          <Icon name="globe" size={13} class="shrink-0 text-faint" />
          <input {...plainText} class="min-w-0 flex-1 bg-transparent font-mono text-xs outline-none placeholder:text-faint" aria-label="Preview URL" placeholder="localhost:5173" bind:value={urlDraft} autocomplete="off" />
        </div>
        <button type="submit" class="icon-btn" aria-label="Load URL" title="Load"><Icon name="arrowRight" size={16} /></button>
      </form>
      <div class="flex shrink-0 items-center gap-1 border-b border-line px-2 py-1.5" role="group" aria-label="Device preset">
        {#each DEVICES as d (d.id)}
          <button type="button" class="icon-btn" aria-pressed={device === d.id} aria-label={d.label} title="{d.label} · {d.w}" onclick={() => (device = d.id)}><Icon name={d.icon} size={16} /></button>
        {/each}
        {#if daemon.state.preview}
          <span class="ml-auto flex items-center gap-1.5 text-2xs {daemon.state.preview.status === 'ready' ? 'text-ok' : 'text-warn'}">
            <span class="size-1.5 rounded-full bg-current"></span>dev server :{daemon.state.preview.port} · {daemon.state.preview.status}
          </span>
        {/if}
      </div>
      <div class="flex min-h-0 flex-1 justify-center overflow-auto bg-bg p-3">
        <div class="flex h-full max-w-full flex-col items-center justify-center gap-3 rounded-xl border border-dashed border-border bg-surface p-6 text-center text-xs text-muted" style:width={deviceWidth} data-testid="browser-frame">
          <Icon name={DEVICES.find((d) => d.id === device)?.icon ?? "monitor"} size={30} class="text-faint" />
          {#if browserUrl}
            <p class="max-w-full truncate font-mono text-fg" title={browserUrl}>{browserUrl}</p>
            <p data-testid="browser-unavailable">{i18n.t("right.browserUnavailable")}</p>
            {#if !openable(browserUrl)}<p class="text-warn">Only https URLs (or http on localhost) can be previewed.</p>{/if}
          {:else}
            <p>Enter a URL or start a dev server. Tamma will point the preview here automatically.</p>
          {/if}
        </div>
      </div>
    </Tabs.Content>
    {/if}

    <!-- Simulator ----------------------------------------------------------->
    {#if i18n.simulatorEnabled}
    <Tabs.Content value="simulator" class="min-h-0 flex-1 overflow-y-auto p-3">
      {#if daemon.state.simulator}
        {@const sim = daemon.state.simulator}
        <div class="card flex items-center gap-3 p-3">
          <span class="flex size-10 items-center justify-center rounded-lg bg-raised"><Icon name="smartphone" size={20} /></span>
          <div class="min-w-0 flex-1">
            <p class="truncate text-sm font-semibold">{sim.name}</p>
            <p class="text-xs text-muted">{sim.platform === "ios" ? "iOS Simulator" : "Android Emulator"}</p>
          </div>
          <span class="chip {sim.status === 'booted' ? 'border-ok/40 bg-ok/10 text-ok' : sim.status === 'booting' ? 'border-warn/40 bg-warn/10 text-warn' : 'text-muted'}">{sim.status}</span>
        </div>
        <div class="mx-auto mt-4 flex aspect-[9/19] w-48 flex-col items-center justify-center gap-2 rounded-[2rem] border-4 border-border bg-bg p-4 text-center text-2xs text-muted" data-testid="simulator-frame">
          <Icon name="smartphone" size={24} class="text-faint" />
          {sim.status === "booted" ? "60fps mirroring is not available in this build. Open Externally hands the booted device to Simulator.app." : "Waiting for the device to boot…"}
        </div>
        {#if sim.platform !== "ios"}<p class="mt-3 text-center text-2xs text-muted">Open Externally is available for the iOS Simulator only.</p>{/if}
      {:else}
        <div class="flex flex-col items-center gap-2 py-10 text-center text-xs text-muted">
          <Icon name="smartphone" size={26} class="text-faint" />
          No simulator booted. Devices are discovered from installed Xcode / Android SDK tooling only (D5-5).
        </div>
      {/if}
    </Tabs.Content>
    {/if}

    <!-- Diff / PR (opt-in via Settings -> Show Diff / PR tab) --------------->
    {#if ui.showDiffPrTab}
    <Tabs.Content value="diff" class="flex min-h-0 flex-1 flex-col">
      {#if pr}
        <div class="flex shrink-0 items-center gap-2 border-b border-line px-3 py-2 text-xs" data-testid="pr-card">
          <Icon name="pr" size={15} class="text-faint" />
          <span class="font-semibold">PR #{pr.number}</span>
          <span class="chip !h-5 text-2xs">{pr.state}</span>
          <span class="ml-auto flex items-center gap-1 {pr.checks === 'passing' ? 'text-ok' : pr.checks === 'failing' ? 'text-danger' : 'text-warn'}">
            <Icon name={pr.checks === "passing" ? "check" : pr.checks === "failing" ? "x" : "circleDashed"} size={13} stroke={2.25} />checks {pr.checks}
          </span>
        </div>
      {/if}
      <div class="flex shrink-0 items-center gap-2 border-b border-line px-3 py-1.5">
        <div class="seg" role="tablist" aria-label="Diff views">
          <button type="button" role="tab" aria-selected={diffView === "turn"} onclick={() => (diffView = "turn")}>Turn</button>
          <button type="button" role="tab" aria-selected={diffView === "checkpoints"} onclick={() => (diffView = "checkpoints")}>Checkpoints</button>
          <button type="button" role="tab" aria-selected={diffView === "pr"} onclick={() => (diffView = "pr")} disabled={!pr}>PR &amp; CI</button>
        </div>
      </div>
      {#if daemon.state.localMergeBases[daemon.state.activeProjectId ?? ""]}
        <p class="px-3 py-2 text-xs text-ok">Merged into {daemon.state.localMergeBases[daemon.state.activeProjectId ?? ""]} locally</p>
      {/if}
      {#if diffView === "checkpoints" || (diffView === "turn" && !diff && daemon.state.checkpoints.some(cp => cp.projectId === daemon.state.activeProjectId))}
        <CheckpointsPanel focusId={ui.focusCheckpoint} focusRequest={ui.focusCheckpointRequest} />
      {:else if diffView === "pr" && pr}
        <PrPanel repo={repoOf(pr.url)} number={pr.number} stackId={daemon.state.activeProjectId ?? "default"} />
      {:else}
        {#if diff && totals}
          <div class="shrink-0 border-b border-line px-3 py-2">
            <p class="flex items-center gap-2 text-xs">
              <span class="chip !h-5 text-2xs uppercase">{diff.scope}</span>
              <span class="min-w-0 flex-1 truncate font-medium" title={diff.label}>{diff.label}</span>
              <span class="text-ok">+{totals.add}</span><span class="text-danger">−{totals.del}</span>
            </p>
            <div class="mt-2 flex flex-wrap gap-1" role="group" aria-label="Changed files">
              <button type="button" class="chip {fileFilter === null ? 'border-accent text-accent' : 'hover:bg-surface-2'}" aria-pressed={fileFilter === null} onclick={() => (fileFilter = null)}>All {diff.files.length}</button>
              {#each diff.files as f (f.path)}
                <button type="button" class="chip max-w-full font-mono {fileFilter === f.path ? 'border-accent text-accent' : 'hover:bg-surface-2'}" aria-pressed={fileFilter === f.path} title={f.path} onclick={() => (fileFilter = fileFilter === f.path ? null : f.path)}>
                  <span class="truncate">{f.path.split("/").at(-1)}</span>
                </button>
              {/each}
            </div>
          </div>
          <VirtualStream items={diffRows} row={diffRow} label="Diff hunks" estimateSize={20} followTail={false} class="min-h-0 flex-1 font-mono text-2xs leading-5" testId="diff-viewer" />
        {:else}
          <div class="flex flex-col items-center gap-2 py-10 text-center text-xs text-muted">
            <Icon name="fileDiff" size={26} class="text-faint" />
            {pr ? "No changes to show yet. Tamma posts them after each coding turn." : "No PR or diff for this project yet."}
          </div>
        {/if}
      {/if}
    </Tabs.Content>
    {/if}
  </Tabs.Root>
</aside>
