<!--
  Settings → Git & worktrees: the repositories Tamma knows about and the
  working copies it has created. `show` picks one list (Settings shows them as
  separate pages); without it both render.
-->
<script lang="ts">
  import { normalizeWorktrees } from "../../inspect/pr";
  import { daemon } from "../../stores/daemon.svelte";

  let { show = undefined }: { show?: "projects" | "worktrees" } = $props();

  const worktrees = $derived(daemon.connection.phase === "connected"
    ? daemon.request("daemon_call", { op: { op: "worktree_list" } }).then(normalizeWorktrees)
    : Promise.resolve([]));
  const projects = $derived(daemon.state.projects.filter((project) => !project.scratch));
</script>

<section class="mx-auto flex max-w-[44rem] flex-col gap-4 {show === undefined ? 'p-6' : 'px-6 pb-6'}" data-testid="projects-settings">
  {#if show === undefined}<h2 class="text-base font-semibold">Projects &amp; Worktrees</h2>{/if}
  {#if show !== "worktrees"}
    {#if show === undefined}<h3 class="text-[13px] font-semibold">Projects</h3>{/if}
    <ul class="card max-h-[32rem] divide-y divide-line overflow-y-auto text-[13px]" aria-label="Projects" data-testid="projects-list">
      {#each projects as project (project.id)}
        <li class="flex items-center justify-between gap-4 px-4 py-2.5">
          <span class="min-w-0 truncate font-medium">{project.name}</span>
          {#if project.branch}<span class="shrink-0 truncate font-mono text-xs text-faint">{project.branch}</span>{/if}
        </li>
      {:else}<li class="px-4 py-3 text-muted">No registered projects.</li>{/each}
    </ul>
  {/if}
  {#if show !== "projects"}
    {#if show === undefined}<h3 class="text-[13px] font-semibold">Worktrees</h3>{/if}
    {#await worktrees}<p class="text-[13px] text-muted">Loading worktrees…</p>
    {:then rows}
      <ul class="card max-h-[32rem] divide-y divide-line overflow-y-auto text-[13px]" aria-label="Worktrees" data-testid="worktrees-list">
        {#each rows as row (row.id)}
          <li class="flex items-center justify-between gap-4 px-4 py-2.5"><span class="min-w-0 truncate font-mono text-xs">{row.branch} · {row.id}</span></li>
        {:else}<li class="px-4 py-3 text-muted">No registered worktrees.</li>{/each}
      </ul>
    {:catch}<p class="text-[13px] text-muted">Worktrees are unavailable.</p>{/await}
  {/if}
</section>
