<!--
  D9-4 thread tree: tammad's durable thread tree (`thread.tree`) with
  worktree / provider badges, fork (`thread.delegate` with fork_from),
  merge-back for finished worktree threads and cancel, plus the
  multi-provider review panel matrix (siblings sharing a panel_id).
-->
<script lang="ts">
  import { plainText } from "../../text-entry";
  import { providerLabel } from "../../usage/model";
  import { obj } from "../../ipc/daemon-ops";
  import { untrack } from "svelte";
  import { actionsFor, flatten, normalizeTree, panels, rootsOf, type ThreadNode } from "../../threads/tree";
  import { isolate } from "../../i18n/bidi";
  import { i18n } from "../../i18n/i18n.svelte";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import { usage } from "../../stores/usage.svelte";
  import { onlyTryAgain } from "../../usage/limits";
  import TryAgainButton from "../usage/TryAgainButton.svelte";
  import { dockStatusLabel, formatStatusLabel, isCompletionAllDone, isLeadAllDone, plainDockErrorReason } from "../../workflows/completion";
  import Icon from "../primitives/Icon.svelte";
  import TamStamp from "../primitives/TamStamp.svelte";
  import MergeCommand from "../canvas/MergeCommand.svelte";

  let roots = $state<{ id: string; title: string; projectId: string }[]>([]);
  let rootId = $state<string | null>(null);
  let root = $state<ThreadNode | null>(null);
  let collapsed = $state<Set<string>>(new Set());
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);
  /** A merge-back into the person's own checkout waits on the child's branch. */
  let readyToMerge = $state<{ message: string; command: string } | null>(null);
  let forkFor = $state<string | null>(null);
  let forkTask = $state("");
  let forkRole = $state("coder");

  const rows = $derived(flatten(root, collapsed));
  /** A thread parked only because the accounts it can use are out of usage. */
  const waitingOnLimits = (n: ThreadNode) => n.workState === "idle" && (n.waitingOn?.length ?? 0) > 0;
  /** This thread's own waited-on accounts that still exist and can run. */
  const waitAccounts = (n: ThreadNode) =>
    usage.accounts.filter((a) => (n.waitingOn ?? []).includes(a.id) && a.checkEnabled !== false && a.status !== "removed");
  const matrix = $derived(panels(root));
  const selected = $derived(rows.find((r) => r.node.id === ui.treeSelection)?.node ?? null);

  async function loadRoots(): Promise<void> {
    try {
      const pid = daemon.state.activeProjectId;
      const matches = rootsOf(await daemon.request("daemon_call", { op: { op: "thread_list", ...(pid ? {project_id:pid} : {}), limit: 500 } }));
      if (pid !== daemon.state.activeProjectId) return;
      roots = matches.filter(r => !pid || r.projectId === pid);
      if (!roots.some((r) => r.id === rootId)) rootId = (roots.find((r) => r.projectId === pid) ?? roots[0])?.id ?? null;
      await loadTree();
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    }
  }

  async function loadTree(): Promise<void> {
    if (!rootId) {
      root = null;
      return;
    }
    try {
      const requested = rootId;
      const result = await daemon.call({ op: "thread_tree", thread_id: requested });
      if (requested !== rootId) return;
      root = normalizeTree(result).root;
      error = null;
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    }
  }
  $effect(() => {
    void daemon.state.activeProjectId;
    for (const thread of daemon.projectSubThreads) void thread.status;
    void daemon.activeThread.length;
    untrack(() => void loadRoots());
  });

  function toggle(id: string): void {
    const next = new Set(collapsed);
    if (next.has(id)) next.delete(id);
    else next.add(id);
    collapsed = next;
  }

  async function act(label: string, op: Parameters<typeof daemon.request<"daemon_call">>[1]["op"]): Promise<void> {
    notice = null;
    readyToMerge = null;
    error = null;
    try {
      const result = await daemon.request("daemon_call", { op });
      const diff = obj(obj(result)["diff"]);
      const branch = typeof diff["branch"] === "string" ? diff["branch"].replace(/^refs\/heads\//, "") : "";
      if (op.op === "thread_merge_back" && diff["landing"] === "ready_to_merge" && branch) {
        readyToMerge = {
          message: typeof diff["message"] === "string" ? diff["message"] : "",
          command: `git merge ${branch}`,
        };
      }
      const outcomes = obj(result)["outcomes"];
      const kept = (op.op === "thread_cancel" && Array.isArray(outcomes) ? outcomes : [])
        .map((o) => obj(obj(o)["detail"])["nested_repositories"])
        .filter((n): n is string => typeof n === "string" && n.length > 0);
      if (kept.length > 0) label = `${label} · ${i18n.t("completion.nestedCheckout", { names: isolate(kept.join(", ")) })}`;
      notice = readyToMerge
        ? null
        : op.op === "thread_merge_back" && Array.isArray(diff["files"])
          ? `${label} · ${diff["files_changed"]} files · ${diff["files"].join(", ")}`
          : label;
      await loadTree();
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    }
  }

  async function fork(e: SubmitEvent, parent: string): Promise<void> {
    e.preventDefault();
    if (!forkTask.trim()) return;
    await act(`Forked ${parent} → ${forkRole}`, { op: "thread_fork", parent_thread_id: parent, role: forkRole, task: forkTask.trim() });
    forkFor = null;
    forkTask = "";
  }

  const stateTone = (s: string) => (s === "working" || s === "idle" ? "text-ok" : s.startsWith("waiting") ? "text-warn" : s === "failed" ? "text-danger" : "text-faint");
</script>

<div class="flex h-full min-h-0" data-testid="thread-tree">
  <div class="flex min-w-0 flex-1 flex-col">
    <div class="flex h-9 shrink-0 items-center gap-2 border-b border-line px-2 text-xs">
      <Icon name="threads" size={14} class="text-faint" />
      <select data-testid="tree-root-select" class="field !h-7 !w-auto max-w-64 !py-0 text-xs" bind:value={rootId} onchange={() => void loadTree()} aria-label="Root thread">
        {#each roots as r (r.id)}
          <option value={r.id}>{r.title}</option>
        {/each}
      </select>
      <button data-testid="tree-refresh" type="button" class="icon-btn ml-auto" aria-label="Refresh thread tree" onclick={() => void loadRoots()}><Icon name="refresh" size={14} /></button>
    </div>
    {#if error}<p class="px-3 py-1 text-xs text-danger" role="alert">{error}</p>{/if}
    {#if notice}<p class="px-3 py-1 text-xs text-ok" role="status">{notice}</p>{/if}
    {#if readyToMerge}<div class="px-3 py-1 text-xs"><MergeCommand message={readyToMerge.message} command={readyToMerge.command} /></div>{/if}
    <ul class="min-h-0 flex-1 overflow-y-auto py-1" role="tree" aria-label="Thread tree">
      {#each rows as r (r.node.id)}
        {@const a = actionsFor(r.node, r.depth === 0)}
        <li role="treeitem" aria-selected={ui.treeSelection === r.node.id} aria-expanded={r.hasChildren ? !collapsed.has(r.node.id) : undefined} data-testid="tree-node" data-thread={r.node.id}>
          <div class="group flex items-center gap-1.5 py-1 pr-2 text-xs {ui.treeSelection === r.node.id ? 'bg-active' : 'hover:bg-hover'}" style:padding-left="{8 + r.depth * 16}px">
            {#if r.hasChildren}
              <button data-testid="tree-toggle-{r.node.id}" type="button" class="text-faint" aria-label="{collapsed.has(r.node.id) ? 'Expand' : 'Collapse'} {r.node.title}" onclick={() => toggle(r.node.id)}><Icon name={collapsed.has(r.node.id) ? "chevronRight" : "chevronDown"} size={12} /></button>
            {:else}
              <span class="w-3"></span>
            {/if}
            <button data-testid="tree-select-{r.node.id}"
              type="button"
              class="flex min-w-0 flex-1 items-center gap-1.5 truncate text-left"
              onclick={() => {
                ui.treeSelection = r.node.id;
                daemon.markAgentMessagesRead(r.node.id);
              }}
            >
              <span class="truncate">{r.node.title}</span>
              {#if daemon.hasUnreadAgentMessages(r.node.id)}
                <span
                  class="inline-block size-2 shrink-0 rounded-full bg-agent-msg"
                  data-testid="unread-agent-dot"
                  role="img"
                  aria-label="Unread message from agent"
                  title="Unread message from agent"
                ></span>
              {/if}
            </button>
            <span class="text-2xs text-faint">{r.node.role}</span>
            {#if r.node.workspaceMode === "worktree"}<span class="chip !h-5 font-mono text-2xs" title={r.node.branch ?? "worktree"}><Icon name="branch" size={10} />worktree</span>{/if}
            {#if r.node.provider}<span class="chip !h-5 text-2xs" title={r.node.model ?? ""}>{providerLabel(r.node.provider)}</span>{/if}
            <span class="flex w-28 items-center justify-end truncate text-right text-2xs {stateTone(r.node.workState)}">
              {#if r.node.workState === "completed" && r.depth === 0 && isCompletionAllDone(daemon.state.completions[r.node.id])}
                <TamStamp size={16} />
              {:else if r.node.workState === "completed" && r.depth > 0}
                <span class="text-ok" aria-label={i18n.t("dock.status.done")} data-testid="dock-subagent-done">✓</span>
              {:else if r.node.workState === "failed" && r.node.lastError}
                <span class="truncate" title={plainDockErrorReason(r.node.lastError)}>{plainDockErrorReason(r.node.lastError)}</span>
              {:else}
                {formatStatusLabel(r.node.workState)}
              {/if}
            </span>
            <span class="flex gap-0.5">
              <button data-testid="tree-fork-{r.node.id}" type="button" class="icon-btn !size-6" disabled={!a.fork} aria-label="Fork {r.node.title}" title="Fork" onclick={() => (forkFor = forkFor === r.node.id ? null : r.node.id)}><Icon name="fork" size={13} /></button>
              <button data-testid="tree-merge-{r.node.id}" type="button" class="icon-btn !size-6" disabled={!a.mergeBack} aria-label="Merge back {r.node.title}" title="Merge back into parent" onclick={() => void act(`Merged ${r.node.title} back`, { op: "thread_merge_back", thread_id: r.node.id })}><Icon name="merge" size={13} /></button>
              <button data-testid="tree-cancel-{r.node.id}" type="button" class="icon-btn !size-6" disabled={!a.cancel} aria-label="Cancel {r.node.title}" title="Cancel" onclick={() => void act(`Cancelled ${r.node.title}`, { op: "thread_cancel", thread_id: r.node.id, reason: "cancelled from desktop" })}><Icon name="stop" size={13} /></button>
            </span>
          </div>
          {#if forkFor === r.node.id}
            <form class="flex items-center gap-1.5 py-1 pr-2" style:padding-left="{28 + r.depth * 16}px" onsubmit={(e) => void fork(e, r.node.id)} aria-label="Fork {r.node.title}">
              <select data-testid="tree-fork-role" class="field !h-7 !w-auto !py-0 text-xs" bind:value={forkRole} aria-label="Fork role">
                <option value="coder">coder</option><option value="reviewer">reviewer</option><option value="tester">tester</option><option value="researcher">researcher</option>
              </select>
              <input {...plainText} data-testid="tree-fork-task" class="field !h-7 flex-1 text-xs" placeholder="Task for the fork" bind:value={forkTask} aria-label="Fork task" />
              <button data-testid="tree-fork-submit" type="submit" class="btn btn-sm">Fork</button>
            </form>
          {/if}
        </li>
      {/each}
      {#each daemon.projectSubThreads.filter(s => s.workflowStage) as sub (sub.id)}
        <li class="px-3 py-1 text-xs">
          <button data-testid="tree-open-subthread-{sub.id}" type="button" class="inline-flex items-center gap-1.5" onclick={() => {ui.dockTab = sub.id; ui.setDockPanel("threads");}}>
            <span>{sub.title}</span>
            <span aria-hidden="true">·</span>
            {#if sub.status === "done"}
              {#if isLeadAllDone(sub, daemon.projectSubThreads, daemon.state.completions)}
                <TamStamp size={15} animate={false} interactive={false} />
              {:else}
                <span class="text-ok" aria-label={i18n.t("dock.status.done")}>✓</span>
              {/if}
            {:else if sub.status === "error"}
              <span class="max-w-48 truncate text-danger">{plainDockErrorReason(sub)}</span>
            {:else}
              <span>{dockStatusLabel(sub.status)}</span>
            {/if}
          </button>
        </li>
      {/each}
      {#if !rows.length && !daemon.projectSubThreads.some(s => s.workflowStage)}
        <li class="px-3 py-6 text-center text-xs text-faint">{error ? "" : "No threads yet."}</li>
      {/if}
    </ul>
  </div>
  <aside class="w-72 shrink-0 overflow-y-auto border-l border-line p-2.5 text-xs" aria-label="Review panels" data-testid="panel-matrix">
    <h4 class="eyebrow mb-1.5">Review panels</h4>
    {#each matrix as m (m.panelId)}
      <div class="mb-2 rounded-lg border border-line p-2">
        <p class="mb-1 truncate font-medium">{m.title}</p>
        <table class="w-full text-xs">
          <tbody>
            {#each m.columns as c (c.threadId)}
              <tr>
                <td class="py-0.5">{providerLabel(c.provider)}</td>
                <td class="truncate py-0.5 font-mono text-2xs text-faint">{c.model}</td>
                <td class="py-0.5 text-right {stateTone(c.status)}">{formatStatusLabel(c.status)}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {:else}
      <p class="text-faint">No multi-provider review panel in this tree.</p>
    {/each}
    {#if selected}
      <h4 class="eyebrow mt-3 mb-1">Selected</h4>
      <dl class="grid grid-cols-[auto_1fr] gap-x-2 gap-y-0.5 text-xs">
        {#if waitingOnLimits(selected)}
          {@const mine = waitAccounts(selected)}
          {@const silent = onlyTryAgain(mine)}
          <dt class="text-faint">Waiting</dt>
          <dd role="status" data-testid="thread-waiting-limits">
            {silent.length ? i18n.t("limits.cantTellNamed", { account: silent.map((a) => a.label).join(", ") }) : i18n.t("limits.workResumesUnknown")}
            {#each mine as a (a.id)}
              <span class="ms-1"><TryAgainButton id={a.id} label={a.label} /></span>
            {/each}
          </dd>
        {:else if selected.lastError}<dt class="text-faint">Error</dt><dd role="alert" class="text-danger">{selected.lastError}</dd>{/if}
        <dt class="text-faint">Thread</dt><dd class="truncate font-mono">{selected.id}</dd>
        <dt class="text-faint">Model</dt><dd class="truncate">{selected.model ?? "—"}</dd>
        <dt class="text-faint">Workspace</dt><dd>{selected.workspaceMode}{selected.branch ? ` · ${selected.branch}` : ""}</dd>
      </dl>
    {/if}
  </aside>
</div>
