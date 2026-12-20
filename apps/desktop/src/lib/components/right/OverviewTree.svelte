<!--
  Accessible, live-updating Epics → Stories → Tasks tree for the Right-Pane Overview (D15-26).
  Every branch and leaf pairs accessible theme-token colour with an explicit icon and status label
  (never colour alone), rolls up child progress onto parent branches, highlights the active path,
  and opens the clicked node's spec, plan, run, or thread.
-->
<script lang="ts">
  import { isolate } from "../../i18n/bidi";
  import { i18n } from "../../i18n/i18n.svelte";
  import { STATUS_META, type OverviewNodeTarget, type OverviewTreeNode } from "../../overview/model";
  import Icon from "../primitives/Icon.svelte";

  let {
    root,
    onSelect,
  }: {
    root: OverviewTreeNode;
    onSelect: (node: OverviewTreeNode, target: OverviewNodeTarget) => void;
  } = $props();

  let collapsed = $state<Record<string, boolean>>({});

  function isExpanded(node: OverviewTreeNode): boolean {
    if (node.id in collapsed) return !collapsed[node.id];
    // Expand project, active path, and top-level epics by default; collapse completed leaf epics.
    return node.kind === "project" || node.onActivePath || node.status !== "done";
  }

  function toggle(id: string, currentlyExpanded: boolean): void {
    collapsed = { ...collapsed, [id]: currentlyExpanded };
  }
</script>

{#snippet renderNode(node: OverviewTreeNode, depth: number)}
  {@const meta = STATUS_META[node.status]}
  {@const hasChildren = node.children.length > 0}
  {@const expanded = hasChildren && isExpanded(node)}
  {@const rollup = node.rollup}
  {@const isDeepestActive = node.onActivePath && !node.children.some((c) => c.onActivePath)}
  <li
    class="list-none"
    data-testid="overview-tree-node"
    data-node-id={node.id}
    data-node-kind={node.kind}
    data-status={node.status}
    data-active-path={node.onActivePath ? "true" : "false"}
  >
    <div
      class="group flex items-start gap-1.5 rounded-md border px-2 py-1.5 transition-colors {node.onActivePath
        ? 'border-accent/50 bg-accent/10'
        : 'border-transparent hover:border-line hover:bg-surface-2'}"
      style:margin-inline-start="{depth * 12}px"
    >
      {#if hasChildren}
        <button
          type="button"
          class="mt-0.5 flex size-4 shrink-0 items-center justify-center rounded text-muted hover:bg-raised hover:text-fg"
          aria-expanded={expanded}
          aria-label={`${node.title}: ${expanded ? i18n.t("overview.tree.collapse") : i18n.t("overview.tree.expand")}`}
          onclick={() => toggle(node.id, expanded)}
          data-testid="overview-tree-toggle"
        >
          <Icon name={expanded ? "chevronDown" : "chevronRight"} size={12} class={expanded ? "" : "rtl:-scale-x-100"} />
        </button>
      {:else}
        <span class="mt-0.5 inline-flex size-4 shrink-0 items-center justify-center text-faint" aria-hidden="true">
          <span class="size-1.5 rounded-full {meta.fillClass}"></span>
        </span>
      {/if}

      {#snippet nodeBody()}
        <div class="flex flex-wrap items-center gap-1.5">
          <!-- Its own bidi paragraph: an English title in Arabic loses its end to the ellipsis, not its start. -->
          <span dir="auto" class="min-w-24 flex-1 truncate text-xs font-medium text-fg rtl:text-right" title={isolate(node.title)}>{node.title}</span>
          <span
            class="inline-flex shrink-0 items-center gap-1 rounded-full border px-1.5 py-0.5 text-[10px] leading-none font-medium {meta.badgeClass}"
            data-testid="overview-tree-status"
          >
            <Icon name={meta.icon} size={10} />
            <span>{i18n.t(meta.labelKey)}</span>
          </span>
        </div>

        {#if hasChildren}
          <div class="mt-1 flex items-center gap-2">
            <div
              class="flex h-1.5 flex-1 overflow-hidden rounded-full bg-raised"
              role="progressbar"
              aria-valuenow={rollup.pct}
              aria-valuemin={0}
              aria-valuemax={100}
              aria-label={i18n.t("overview.tree.progress", { done: rollup.done, total: rollup.total })}
            >
              {#if rollup.done > 0}
                <span class="h-full bg-ok" style:width="{(rollup.done / rollup.total) * 100}%"></span>
              {/if}
              {#if rollup.inReview > 0}
                <span class="h-full bg-info" style:width="{(rollup.inReview / rollup.total) * 100}%"></span>
              {/if}
              {#if rollup.inProgress > 0}
                <span class="h-full bg-accent" style:width="{(rollup.inProgress / rollup.total) * 100}%"></span>
              {/if}
              {#if rollup.waitingOnPerson > 0}
                <span class="h-full bg-warn" style:width="{(rollup.waitingOnPerson / rollup.total) * 100}%"></span>
              {/if}
              {#if rollup.blocked > 0}
                <span class="h-full bg-danger" style:width="{(rollup.blocked / rollup.total) * 100}%"></span>
              {/if}
            </div>
            <span class="shrink-0 font-mono text-[10px] text-muted tabular-nums">
              {rollup.done}/{rollup.total}
            </span>
          </div>
        {:else if node.reason}
          <p class="mt-0.5 truncate text-[11px] text-muted rtl:text-right" title={isolate(node.reason)} dir="auto">{node.reason}</p>
        {:else if node.subtitle}
          <p dir="auto" class="mt-0.5 truncate text-[11px] text-faint rtl:text-right">{node.subtitle}</p>
        {/if}
      {/snippet}
      <!-- A node with nothing to open is plain text, not a button that does nothing. -->
      {#if node.target.kind === "none"}
        <div class="min-w-0 flex-1 text-start" aria-current={isDeepestActive ? "location" : undefined} data-testid="overview-tree-select" data-actionable="false">
          {@render nodeBody()}
        </div>
      {:else}
        <button
          type="button"
          class="min-w-0 flex-1 text-start"
          aria-current={isDeepestActive ? "location" : undefined}
          onclick={() => onSelect(node, node.target)}
          data-testid="overview-tree-select"
          data-actionable="true"
        >
          {@render nodeBody()}
        </button>
      {/if}
    </div>

    {#if expanded}
      <ul class="mt-0.5 flex flex-col gap-0.5">
        {#each node.children as child (child.id)}
          {@render renderNode(child, depth + 1)}
        {/each}
      </ul>
    {/if}
  </li>
{/snippet}

<ul aria-label={i18n.t("overview.tree.heading")} class="flex flex-col gap-0.5" data-testid="overview-tree">
  {@render renderNode(root, 0)}
</ul>
