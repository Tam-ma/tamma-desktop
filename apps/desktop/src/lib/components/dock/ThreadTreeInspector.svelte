<!--
  D9-4 thread tree: tammad's durable thread tree (`thread.tree`) with
  worktree / provider badges, fork (`thread.delegate` with fork_from),
  merge-back for finished worktree threads and cancel, plus the
  multi-provider review panel matrix (siblings sharing a panel_id).
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import { untrack } from "svelte";
  import { actionsFor, flatten, normalizeTree, panels, rootsOf, type ThreadNode } from "../../threads/tree";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import Icon from "../primitives/Icon.svelte";

  let roots = $state<{ id: string; title: string; projectId: string }[]>([]);
  let rootId = $state<string | null>(null);
  let root = $state<ThreadNode | null>(null);
  let collapsed = $state<Set<string>>(new Set());
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);
  let forkFor = $state<string | null>(null);
  let forkTask = $state("");
  let forkRole = $state<"coder" | "reviewer" | "tester" | "researcher">("coder");

  const rows = $derived(flatten(root, collapsed));
  const matrix = $derived(panels(root));
  const selected = $derived(rows.find((r) => r.node.id === ui.treeSelection)?.node ?? null);

  async function loadRoots(): Promise<void> {
    try {
      roots = rootsOf(await daemon.request("daemon_call", { op: { op: "thread_list", limit: 50 } }));
      const pid = daemon.state.activeProjectId;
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
      root = normalizeTree(await daemon.request("daemon_call", { op: { op: "thread_tree", thread_id: rootId } })).root;
      error = null;
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    }
  }
  $effect(() => {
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
    error = null;
    try {
      await daemon.request("daemon_call", { op });
      notice = label;
      await loadTree();
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    }
  }

  async function fork(e: SubmitEvent, parent: string): Promise<void> {
    e.preventDefault();
    if (!forkTask.trim()) return;
    await act(i18n.t("tree.forked", { parent: i18n.ltr(parent), role: i18n.t(`role.${forkRole}`) }), { op: "thread_fork", parent_thread_id: parent, role: forkRole, task: forkTask.trim() });
    forkFor = null;
    forkTask = "";
  }

  const stateTone = (s: string) => (s === "working" || s === "idle" ? "text-ok" : s.startsWith("waiting") ? "text-warn" : s === "failed" ? "text-danger" : "text-faint");
</script>

<div class="flex h-full min-h-0" data-testid="thread-tree">
  <div class="flex min-w-0 flex-1 flex-col">
    <div class="flex h-9 shrink-0 items-center gap-2 border-b border-line px-2 text-xs">
      <Icon name="threads" size={14} class="text-faint" />
      <select class="field !h-7 !w-auto max-w-64 !py-0 text-xs" bind:value={rootId} onchange={() => void loadTree()} aria-label={i18n.t("tree.root")}>
        {#each roots as r (r.id)}
          <option value={r.id}>{r.title}</option>
        {/each}
      </select>
      <button type="button" class="icon-btn ms-auto" aria-label={i18n.t("tree.refresh")} onclick={() => void loadTree()}><Icon name="refresh" size={14} /></button>
    </div>
    {#if error}<p class="px-3 py-1 text-xs text-danger" role="alert">{error}</p>{/if}
    {#if notice}<p class="px-3 py-1 text-xs text-ok" role="status">{notice}</p>{/if}
    <ul class="min-h-0 flex-1 overflow-y-auto py-1" role="tree" aria-label={i18n.t("dock.panel.tree")}>
      {#each rows as r (r.node.id)}
        {@const a = actionsFor(r.node, r.depth === 0)}
        <li role="treeitem" aria-selected={ui.treeSelection === r.node.id} aria-expanded={r.hasChildren ? !collapsed.has(r.node.id) : undefined} data-testid="tree-node" data-thread={r.node.id}>
          <div class="group flex items-center gap-1.5 py-1 pe-2 text-xs {ui.treeSelection === r.node.id ? 'bg-active' : 'hover:bg-hover'}" style:padding-inline-start="{8 + r.depth * 16}px">
            {#if r.hasChildren}
              <button type="button" class="text-faint" aria-label={collapsed.has(r.node.id) ? i18n.t("tree.expand", { title: r.node.title }) : i18n.t("tree.collapse", { title: r.node.title })} onclick={() => toggle(r.node.id)}><Icon name={collapsed.has(r.node.id) ? "chevronRight" : "chevronDown"} size={12} class={collapsed.has(r.node.id) ? "rtl:-scale-x-100" : ""} /></button>
            {:else}
              <span class="w-3"></span>
            {/if}
            <button
              type="button"
              class="flex min-w-0 flex-1 items-center gap-1.5 truncate text-start"
              onclick={() => {
                ui.treeSelection = r.node.id;
                daemon.markAgentMessagesRead(r.node.id);
              }}
            >
              <span class="truncate" dir="auto">{r.node.title}</span>
              {#if daemon.hasUnreadAgentMessages(r.node.id)}
                <span
                  class="inline-block size-2 shrink-0 rounded-full bg-agent-msg"
                  data-testid="unread-agent-dot"
                  role="img"
                  aria-label={i18n.t("agentMessage.unread")}
                  title={i18n.t("agentMessage.unread")}
                ></span>
              {/if}
            </button>
            <span class="text-2xs text-faint">{r.node.role}</span>
            {#if r.node.workspaceMode === "worktree"}<span class="chip !h-5 font-mono text-2xs" title={r.node.branch ?? i18n.t("tree.worktree")}><Icon name="branch" size={10} />{i18n.t("tree.worktree")}</span>{/if}
            {#if r.node.provider}<span class="chip !h-5 text-2xs" title={r.node.model ?? ""}>{r.node.provider}</span>{/if}
            <span class="w-24 truncate text-right text-2xs {stateTone(r.node.workState)}">{r.node.workState.replace(/_/g, " ")}</span>
            <span class="flex gap-0.5">
              <button type="button" class="icon-btn !size-6" disabled={!a.fork} aria-label={i18n.t("tree.forkOf", { title: r.node.title })} title={i18n.t("tree.fork")} onclick={() => (forkFor = forkFor === r.node.id ? null : r.node.id)}><Icon name="fork" size={13} /></button>
              <button type="button" class="icon-btn !size-6" disabled={!a.mergeBack} aria-label={i18n.t("tree.mergeOf", { title: r.node.title })} title={i18n.t("tree.merge")} onclick={() => void act(i18n.t("tree.merged", { title: r.node.title }), { op: "thread_merge_back", thread_id: r.node.id })}><Icon name="merge" size={13} /></button>
              <button type="button" class="icon-btn !size-6" disabled={!a.cancel} aria-label={i18n.t("tree.cancelOf", { title: r.node.title })} title={i18n.t("common.cancel")} onclick={() => void act(i18n.t("tree.cancelled", { title: r.node.title }), { op: "thread_cancel", thread_id: r.node.id, reason: "cancelled from desktop" })}><Icon name="stop" size={13} /></button>
            </span>
          </div>
          {#if forkFor === r.node.id}
            <form class="flex items-center gap-1.5 py-1 pe-2" style:padding-inline-start="{28 + r.depth * 16}px" onsubmit={(e) => void fork(e, r.node.id)} aria-label={i18n.t("tree.forkOf", { title: r.node.title })}>
              <select class="field !h-7 !w-auto !py-0 text-xs" bind:value={forkRole} aria-label={i18n.t("tree.forkRole")}>
                <option value="coder">{i18n.t("role.coder")}</option><option value="reviewer">{i18n.t("role.reviewer")}</option><option value="tester">{i18n.t("role.tester")}</option><option value="researcher">{i18n.t("role.researcher")}</option>
              </select>
              <input class="field !h-7 flex-1 text-xs" placeholder={i18n.t("tree.forkTask")} bind:value={forkTask} aria-label={i18n.t("tree.forkTask")} />
              <button type="submit" class="btn btn-sm">{i18n.t("tree.fork")}</button>
            </form>
          {/if}
        </li>
      {:else}
        <li class="px-3 py-6 text-center text-xs text-faint">{error ? "" : i18n.t("tree.empty")}</li>
      {/each}
    </ul>
  </div>
  <aside class="w-72 shrink-0 overflow-y-auto border-s border-line p-2.5 text-xs" aria-label={i18n.t("tree.reviews")} data-testid="panel-matrix">
    <h4 class="eyebrow mb-1.5">{i18n.t("tree.reviews")}</h4>
    {#each matrix as m (m.panelId)}
      <div class="mb-2 rounded-lg border border-line p-2">
        <p class="mb-1 truncate font-medium">{m.title}</p>
        <table class="w-full text-xs">
          <tbody>
            {#each m.columns as c (c.threadId)}
              <tr>
                <td class="py-0.5">{c.provider}</td>
                <td class="truncate py-0.5 font-mono text-2xs text-faint" dir="ltr">{c.model}</td>
                <td class="py-0.5 text-end {stateTone(c.status)}"><bdi>{c.status.replace(/_/g, " ")}</bdi></td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {:else}
      <p class="text-faint">{i18n.t("tree.reviewsEmpty")}</p>
    {/each}
    {#if selected}
      <h4 class="eyebrow mt-3 mb-1">{i18n.t("tree.selected")}</h4>
      <dl class="grid grid-cols-[auto_1fr] gap-x-2 gap-y-0.5 text-xs">
        {#if selected.lastError}<dt class="text-faint">{i18n.t("common.error")}</dt><dd role="alert" class="text-danger" dir="auto">{selected.lastError}</dd>{/if}
        <dt class="text-faint">{i18n.t("tree.conversation")}</dt><dd class="truncate font-mono" dir="ltr">{selected.id}</dd>
        <dt class="text-faint">{i18n.t("common.model")}</dt><dd class="truncate" dir="ltr">{selected.model ?? "—"}</dd>
        <dt class="text-faint">{i18n.t("tree.workspace")}</dt><dd><bdi>{selected.workspaceMode}{selected.branch ? ` · ${selected.branch}` : ""}</bdi></dd>
      </dl>
    {/if}
  </aside>
</div>
