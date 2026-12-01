<!--
  Settings → Git & worktrees: the repositories Tamma knows about and the
  working copies it has created. `show` picks one list (Settings shows them as
  separate pages); without it both render.
-->
<script lang="ts">
  import { addProject } from "../../shell/add-project";
  import { i18n } from "../../i18n/i18n.svelte";
  import { normalizeWorktrees } from "../../inspect/pr";
  import { daemon } from "../../stores/daemon.svelte";

  let { show = undefined }: { show?: "projects" | "worktrees" } = $props();

  let editing = $state<string|null>(null);
  let name = $state("");
  let error = $state("");
  let warning = $state("");
  async function change(op: import("../../ipc/daemon-ops").DaemonOp) {
    error = "";
    try {
      await daemon.call(op);
      editing = null;
    } catch(e) { error = e instanceof Error ? e.message : String(e); }
  }

  async function pickProject() {
    const notice = await addProject();
    warning = notice?.level === "info" ? notice.message : "";
    error = notice?.level === "error" ? notice.message : "";
  }

  const worktrees = $derived(daemon.connection.phase === "connected"
    ? daemon.request("daemon_call", { op: { op: "worktree_list" } }).then(normalizeWorktrees)
    : Promise.resolve([]));
  const projects = $derived(daemon.state.projects.filter((project) => !project.scratch));
</script>

<section class="mx-auto flex max-w-[44rem] flex-col gap-4 {show === undefined ? 'p-6' : 'px-6 pb-6'}" data-testid="projects-settings">
  {#if show === undefined}<h2 class="text-base font-semibold">Projects &amp; Worktrees</h2>{/if}
  {#if show !== "worktrees"}
    {#if show === undefined}<h3 class="text-[13px] font-semibold">Projects</h3>{/if}
    <button type="button" class="btn self-start" disabled={!daemon.isLive} onclick={() => void pickProject()}>{i18n.t("project.add")}</button>
    {#if warning}<p role="status" class="text-[13px]">{warning}</p>{/if}
    {#if error}<p role="alert" class="text-danger">{error}</p>{/if}
    <ul class="card max-h-[32rem] divide-y divide-line overflow-y-auto text-[13px]" aria-label="Projects" data-testid="projects-list">
      {#each projects as project (project.id)}
        <li class="flex items-center justify-between gap-4 px-4 py-2.5">
          {#if editing === project.id}
            <form class="flex gap-2" onsubmit={(e) => {e.preventDefault(); void change({op:"project_rename",project_id:project.id,name});}}>
              <input class="field" aria-label="Project name" maxlength="200" bind:value={name}/>
              <button class="btn" disabled={!name.trim()}>Save</button>
              <button type="button" onclick={() => editing=null}>Cancel</button>
            </form>
          {:else}
            <span class="min-w-0 flex-1 truncate font-medium">{project.name}</span>
            {#if project.registered}
              <button onclick={() => { editing=project.id; name=project.name; }}>Rename</button>
              <button onclick={() => void change({op:"project_remove",project_id:project.id})}>Remove</button>
            {/if}
          {/if}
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
