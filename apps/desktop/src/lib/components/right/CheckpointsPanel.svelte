<!--
  D5-4 turn checkpoints: the list (projected CHECKPOINT events), a
  summary-first file list for the selected checkpoint followed by a paged
  hunk reader (`worktree.diff`, "Load more" follows `next_cursor`), and a
  guarded restore — sealed checkpoints only, bound to the worktree's current
  generation so tammad rejects a stale restore.
-->
<script lang="ts">
  import { untrack } from "svelte";
  import { AlertDialog } from "bits-ui";
  import { emptyDiff, mergeDiffPage, readerRows, STATUS_LETTER, diffTotals, type DiffModel, type ReaderRow } from "../../inspect/diff";
  import { normalizeWorktrees, restoreGuard, type Checkpoint, type WorktreeView } from "../../inspect/pr";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import Icon from "../primitives/Icon.svelte";
  import VirtualStream from "../primitives/VirtualStream.svelte";

  const PAGE_ROWS = 400;
  let { focusId = null, focusRequest = 0 }: { focusId?: string | null; focusRequest?: number } = $props();
  const checkpoints = $derived(daemon.state.checkpoints.filter(cp => (!cp.projectId || cp.projectId === daemon.state.activeProjectId)).sort((a, b) => Number(b.threadId === ui.treeSelection) - Number(a.threadId === ui.treeSelection) || b.at - a.at));
  let selectedId = $state<string | null>(null);
  const selected = $derived<Checkpoint | null>(checkpoints.find((c) => c.id === selectedId) ?? checkpoints[0] ?? null);
  let model = $state<DiffModel>(emptyDiff());
  let loading = $state(false);
  let error = $state<string | null>(null);
  let onlyFile = $state<string | null>(null);
  let worktrees = $state<WorktreeView[] | null>(null);
  let confirmOpen = $state(false);
  let restoreMsg = $state<{ ok: boolean; text: string } | null>(null);

  const worktree = $derived(selected && worktrees ? (worktrees.find((w) => w.id === selected.worktreeId) ?? null) : null);
  const guard = $derived(restoreGuard(selected, worktree, daemon.isLive));
  const rows = $derived(readerRows(model, onlyFile));
  const totals = $derived(diffTotals(model));

  async function loadPage(reset: boolean): Promise<void> {
    if (!selected) return;
    const requested = selected.id;
    loading = true;
    error = null;
    try {
      const base = reset ? emptyDiff(selected.id) : model;
      const cursor = reset ? undefined : (base.nextCursor ?? undefined);
      const raw = await daemon.request("daemon_call", {
        op: cursor ? { op: "diff_page", checkpoint_id: selected.id, cursor, max_rows: PAGE_ROWS } : { op: "diff_page", checkpoint_id: selected.id, max_rows: PAGE_ROWS },
      });
      if (requested !== selected?.id) return;
      model = mergeDiffPage(base, raw);
    } catch (e) {
      if (selected?.id === requested) error = e instanceof Error ? e.message : String(e);
    } finally {
      if (selected?.id === requested) loading = false;
    }
  }

  $effect(() => {
    focusRequest;
    if (focusId && focusId === ui.focusCheckpoint && checkpoints.some((checkpoint) => checkpoint.id === focusId)) {
      selectedId = focusId;
      ui.focusCheckpoint = null;
    }
  });

  $effect(() => {
    if (selected?.state !== "open") return;
    const timer = setInterval(() => { if (!loading) void loadPage(true); }, 2000);
    return () => clearInterval(timer);
  });

  async function loadWorktrees(): Promise<void> {
    try {
      worktrees = normalizeWorktrees(await daemon.request("daemon_call", { op: { op: "worktree_list" } }));
    } catch {
      worktrees = null;
    }
  }

  $effect(() => {
    const id = selected?.id;
    if (!id) return;
    untrack(() => {
      onlyFile = null;
      restoreMsg = null;
      model = emptyDiff(id);
      void Promise.all([loadPage(true), loadWorktrees()]);
    });
  });

  async function restore(): Promise<void> {
    if (!selected || !guard.allowed || guard.expectedGeneration === null) return;
    confirmOpen = false;
    try {
      await daemon.request("daemon_call", { op: { op: "checkpoint_restore", checkpoint_id: selected.id, expected_generation: guard.expectedGeneration } });
      restoreMsg = { ok: true, text: `Restored the worktree to ${selected.label}.` };
    } catch (e) {
      restoreMsg = { ok: false, text: e instanceof Error ? e.message : String(e) };
    }
    await loadWorktrees();
  }

  const time = (t: number) => new Date(t).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
</script>

{#snippet readerRow(r: ReaderRow)}
  {#if r.kind === "file"}
    <div class="sticky top-0 flex items-center gap-2 border-y border-line bg-surface-2 px-2 py-1 font-sans text-xs"><span class="font-mono text-2xs text-faint">{STATUS_LETTER[r.file.status]}</span><span class="truncate">{r.file.oldPath ? `${r.file.oldPath} → ` : ""}{r.file.path}</span></div>
  {:else if r.kind === "hunk"}
    <div class="bg-info/8 px-2 text-info">{r.hunk.header}{r.hunk.complete ? "" : " …"}</div>
  {:else if r.kind === "note"}
    <div class="px-2 py-1 font-sans text-faint italic">{r.text}</div>
  {:else}
    <div class="flex whitespace-pre {r.row.kind === 'add' ? 'bg-ok/10' : r.row.kind === 'delete' ? 'bg-danger/10' : ''}">
      <span class="w-9 shrink-0 pr-1 text-right text-dim select-none">{r.row.oldNo ?? ""}</span>
      <span class="w-9 shrink-0 pr-1 text-right text-dim select-none">{r.row.newNo ?? ""}</span>
      <span class="w-3 shrink-0 select-none {r.row.kind === 'add' ? 'text-ok' : r.row.kind === 'delete' ? 'text-danger' : 'text-dim'}">{r.row.kind === "add" ? "+" : r.row.kind === "delete" ? "-" : r.row.kind === "no_newline" ? "\\" : " "}</span>
      <span class="min-w-0">{r.row.text}</span>
    </div>
  {/if}
{/snippet}

<div class="flex min-h-0 flex-1 flex-col" data-testid="checkpoints-panel">
  <ol class="max-h-40 shrink-0 overflow-y-auto border-b border-line p-1.5" aria-label="Turn checkpoints">
    {#each checkpoints as cp (cp.id)}
      <li>
        <button type="button" class="flex w-full items-center gap-2 rounded-md px-2 py-1 text-left text-xs {selected?.id === cp.id ? 'bg-active' : 'hover:bg-hover'}" aria-pressed={selected?.id === cp.id} onclick={() => (selectedId = cp.id)} data-testid="checkpoint-row">
          <Icon name="clock" size={13} class="shrink-0 text-faint" />
          <span class="min-w-0 flex-1 truncate">{cp.label}</span>
          {#if !cp.attributionClean}<span class="text-2xs text-warn" title="Attribution uncertain">uncertain</span>{/if}
          <span class="chip !h-5 text-2xs {cp.state === 'sealed' ? '' : cp.state === 'open' ? 'text-warn' : 'text-faint'}">{cp.state}</span>
          <span class="text-2xs text-faint tabular-nums">{time(cp.at)}</span>
        </button>
      </li>
    {:else}
      <li class="px-2 py-4 text-center text-xs text-faint">No checkpoints yet. Tamma saves one after each coding turn.</li>
    {/each}
  </ol>

  {#if selected}
    <div class="shrink-0 border-b border-line px-3 py-2 text-xs">
      <div class="flex items-center gap-2">
        <span class="min-w-0 flex-1 truncate font-medium">{selected.label}</span>
        <span class="text-ok">+{totals.additions}</span><span class="text-danger">−{totals.deletions}</span>
        <button type="button" class="btn btn-sm" disabled={!guard.allowed} title={guard.reason ?? "Restore the worktree to this checkpoint"} onclick={() => (confirmOpen = true)} data-testid="restore-btn"><Icon name="corner" size={12} />Restore</button>
      </div>
      {#if !guard.allowed && guard.reason}<p class="mt-1 text-2xs text-faint" data-testid="restore-guard">{guard.reason}</p>{/if}
      {#if restoreMsg}<p class="mt-1 text-2xs {restoreMsg.ok ? 'text-ok' : 'text-danger'}" role={restoreMsg.ok ? "status" : "alert"} data-testid="restore-result">{restoreMsg.text}</p>{/if}
      {#if !model.attribution.clean}
        <p class="mt-1.5 rounded-md bg-warn/12 px-2 py-1 text-2xs text-warn" data-testid="attribution-warning">Attribution uncertain: {model.attribution.reasons.join(", ") || "changes outside this turn may be included"}</p>
      {/if}
      <!-- Summary first: every file the page reported, before any hunk. -->
      <ul class="mt-2 flex max-h-28 flex-col gap-0.5 overflow-y-auto" aria-label="Changed files" data-testid="diff-file-list">
        <li>
          <button type="button" class="flex w-full items-center gap-2 rounded px-1.5 py-0.5 text-left text-xs {onlyFile === null ? 'text-accent-2' : 'hover:bg-hover'}" aria-pressed={onlyFile === null} onclick={() => (onlyFile = null)}>All files · {model.files.length}{model.totalFiles > model.files.length ? ` of ${model.totalFiles}` : ""}</button>
        </li>
        {#each model.files as f (f.key)}
          <li>
            <button type="button" class="flex w-full items-center gap-2 rounded px-1.5 py-0.5 text-left font-mono text-2xs {onlyFile === f.key ? 'bg-active text-fg' : 'hover:bg-hover'}" aria-pressed={onlyFile === f.key} onclick={() => (onlyFile = onlyFile === f.key ? null : f.key)}>
              <span class="w-3 text-faint">{STATUS_LETTER[f.status]}</span>
              <span class="min-w-0 flex-1 truncate" title={f.path}>{f.path}</span>
              <span class="text-ok">+{f.additions}</span><span class="text-danger">−{f.deletions}</span>
            </button>
          </li>
        {/each}
      </ul>
    </div>
    {#if error}<p class="px-3 py-2 text-xs text-danger" role="alert">{error}</p>{/if}
    <VirtualStream items={rows} row={readerRow} label="Checkpoint diff" estimateSize={20} followTail={false} class="min-h-0 flex-1 font-mono text-2xs leading-5" testId="paged-diff" />
    <div class="flex shrink-0 items-center gap-2 border-t border-line px-3 py-1.5 text-2xs text-faint">
      <span>{model.pages} page{model.pages === 1 ? "" : "s"} loaded</span>
      {#if model.nextCursor}
        <button type="button" class="btn btn-sm ml-auto" disabled={loading} onclick={() => void loadPage(false)} data-testid="load-more">{loading ? "Loading…" : "Load more"}</button>
      {:else if model.pages > 0}
        <span class="ml-auto">End of diff</span>
      {/if}
    </div>
  {/if}
</div>

<AlertDialog.Root bind:open={confirmOpen}>
  <AlertDialog.Portal>
    <AlertDialog.Overlay class="fixed inset-0 z-40 bg-scrim" />
    <AlertDialog.Content class="fixed top-1/2 left-1/2 z-50 w-[420px] max-w-[92vw] -translate-x-1/2 -translate-y-1/2 dialog-surface p-4">
      <AlertDialog.Title class="text-sm font-semibold">Restore the files to this checkpoint?</AlertDialog.Title>
      <AlertDialog.Description class="mt-2 text-[13px] text-muted">
        {selected?.label ?? ""} will replace the project files{worktree ? ` on ${worktree.branch}` : ""}. Tamma will refuse if the files have changed since this was checked (version {guard.expectedGeneration ?? "?"}).
      </AlertDialog.Description>
      <div class="mt-4 flex justify-end gap-2">
        <AlertDialog.Cancel class="btn btn-sm">Cancel</AlertDialog.Cancel>
        <AlertDialog.Action class="btn btn-sm btn-danger" onclick={() => void restore()}>Restore</AlertDialog.Action>
      </div>
    </AlertDialog.Content>
  </AlertDialog.Portal>
</AlertDialog.Root>
