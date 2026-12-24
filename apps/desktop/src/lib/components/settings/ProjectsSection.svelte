<!--
  Settings → Git & worktrees: the repositories Tamma knows about and the
  working copies it has created. `show` picks one list (Settings shows them as
  separate pages); without it both render.
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import { normalizeWorktrees } from "../../inspect/pr";
  import { daemon } from "../../stores/daemon.svelte";

  let { show = undefined }: { show?: "projects" | "worktrees" } = $props();

  const worktrees = $derived(daemon.connection.phase === "connected"
    ? daemon.request("daemon_call", { op: { op: "worktree_list" } }).then(normalizeWorktrees)
    : Promise.resolve([]));
  const projects = $derived(daemon.state.projects.filter((project) => !project.scratch));
</script>

<section class="mx-auto flex max-w-[44rem] flex-col gap-4 {show === undefined ? 'p-6' : 'px-6 pb-6'}" data-testid="projects-settings">
  {#if show === undefined}<h2 class="text-base font-semibold">{i18n.t("projects.title")}</h2>{/if}
  {#if show !== "worktrees"}
    {#if show === undefined}<h3 class="text-[13px] font-semibold">{i18n.t("settings.page.git.projects")}</h3>{/if}
    <ul class="card max-h-[32rem] divide-y divide-line overflow-y-auto text-[13px]" aria-label={i18n.t("settings.page.git.projects")} data-testid="projects-list">
      {#each projects as project (project.id)}
        <li class="flex items-center justify-between gap-4 px-4 py-2.5">
          <span class="min-w-0 truncate font-medium">{project.name}</span>
          {#if project.branch}<span class="shrink-0 truncate font-mono text-xs text-faint" dir="ltr">{project.branch}</span>{/if}
        </li>
      {:else}<li class="px-4 py-3 text-muted">{i18n.t("projects.empty")}</li>{/each}
    </ul>
  {/if}
  {#if show !== "projects"}
    {#if show === undefined}<h3 class="text-[13px] font-semibold">{i18n.t("settings.page.git.worktrees")}</h3>{/if}
    {#await worktrees}<p class="text-[13px] text-muted">{i18n.t("projects.worktreesLoading")}</p>
    {:then rows}
      <ul class="card max-h-[32rem] divide-y divide-line overflow-y-auto text-[13px]" aria-label={i18n.t("settings.page.git.worktrees")} data-testid="worktrees-list">
        {#each rows as row (row.id)}
          <li class="flex items-center justify-between gap-4 px-4 py-2.5"><span class="min-w-0 truncate font-mono text-xs" dir="ltr">{row.branch} · {row.id}</span></li>
        {:else}<li class="px-4 py-3 text-muted">{i18n.t("projects.worktreesEmpty")}</li>{/each}
      </ul>
    {:catch}<p class="text-[13px] text-muted">{i18n.t("projects.worktreesUnavailable")}</p>{/await}
  {/if}
</section>
