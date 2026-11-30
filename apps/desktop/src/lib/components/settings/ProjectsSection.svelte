<script lang="ts">
  import { normalizeWorktrees } from "../../inspect/pr";
  import { daemon } from "../../stores/daemon.svelte";

  const worktrees = $derived(daemon.connection.phase === "connected"
    ? daemon.request("daemon_call", { op: { op: "worktree_list" } }).then(normalizeWorktrees)
    : Promise.resolve([]));
</script>

<section class="mx-auto grid max-w-3xl gap-3 p-5">
  <h2 class="text-lg font-semibold">Projects &amp; Worktrees</h2>
  <h3 class="font-semibold">Projects</h3>
  <ul>{#each daemon.state.projects.filter((project) => !project.scratch) as project (project.id)}
    <li>{project.name}</li>
  {:else}<li class="text-muted">No registered projects.</li>{/each}</ul>
  <h3 class="font-semibold">Worktrees</h3>
  {#await worktrees}<p>Loading worktrees…</p>
  {:then rows}
    <ul>{#each rows as row (row.id)}
      <li>{row.branch} · {row.id}</li>
    {:else}<li class="text-muted">No registered worktrees.</li>{/each}</ul>
  {:catch}<p class="text-muted">Worktrees are unavailable.</p>{/await}
</section>
