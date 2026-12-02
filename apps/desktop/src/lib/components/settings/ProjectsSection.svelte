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
  import { modelChoices, type ModelChoice } from "../../config/settings-routing";
  import type { MessageKey } from "../../i18n/catalog.en";
  import RepoHygieneChanges from "./RepoHygieneChanges.svelte";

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

  // Each project can chat with its own model; "" follows the model chosen for chat in Settings.
  let choices = $state<ModelChoice[]>([]);
  let chosen = $state<Record<string, string>>({});
  const keyOf = (e: {instance_id: string; model: string}) => `${e.instance_id}\u0000${e.model}`;
  $effect(() => {
    if (daemon.connection.phase !== "connected") return;
    const ids = projects.filter((p) => p.registered).map((p) => p.id);
    if (!ids.length) return;
    void (async () => {
      try {
        choices = modelChoices(await daemon.call({op: "provider_account_list"}));
        for (const id of ids) {
          const own = await daemon.projectTammaModel(id).catch(() => null);
          chosen[id] = own ? keyOf(own) : "";
        }
      } catch { choices = []; }
    })();
  });
  // The repository check: an outcome and counts per project (never file names).
  $effect(() => {
    if (show === "worktrees" || daemon.connection.phase !== "connected") return;
    for (const p of projects.filter((p) => p.registered)) void daemon.loadRepoHygiene(p.id).catch(() => {});
  });
  const HYGIENE: Record<string, { key: MessageKey; cls: string }> = {
    clean: { key: "hygiene.clean", cls: "text-ok" },
    fixed: { key: "hygiene.fixed", cls: "text-ok" },
    "needs-you": { key: "hygiene.needsYou", cls: "text-warn" },
    "secret-tracked-rotate": { key: "hygiene.needsYou", cls: "text-danger" },
    failed: { key: "hygiene.failed", cls: "text-faint" },
    running: { key: "hygiene.running", cls: "text-muted" },
  };
  let showing = $state<string | null>(null);
  async function markReplaced(projectId: string) {
    error = "";
    try { await daemon.markSecretsReplaced(projectId); } catch (e) { error = e instanceof Error ? e.message : String(e); }
  }
  async function checkNow(projectId: string) {
    error = "";
    try { await daemon.checkRepository(projectId, "chat-request"); } catch (e) { error = e instanceof Error ? e.message : String(e); }
  }

  async function chooseModel(projectId: string, key: string) {
    error = "";
    const choice = choices.find((c) => keyOf(c) === key);
    try {
      await daemon.setProjectTammaModel(projectId, choice ? {instance_id: choice.instance_id, model: choice.model} : null);
      chosen[projectId] = key;
    } catch (e) { error = e instanceof Error ? e.message : String(e); }
  }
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
        <li class="flex flex-wrap items-center justify-between gap-x-4 gap-y-1 px-4 py-2.5">
          {#if editing === project.id}
            <form class="flex gap-2" onsubmit={(e) => {e.preventDefault(); void change({op:"project_rename",project_id:project.id,name});}}>
              <input class="field" aria-label="Project name" maxlength="200" bind:value={name}/>
              <button class="btn" disabled={!name.trim()}>Save</button>
              <button type="button" onclick={() => editing=null}>Cancel</button>
            </form>
          {:else}
            <span class="min-w-0 flex-1 truncate font-medium">{project.name}</span>
            {#if project.registered && choices.length}
              <select class="field max-w-[14rem] text-xs" aria-label="Model Tamma uses in {project.name}" data-testid="project-tamma-model"
                value={chosen[project.id] ?? ""} onchange={(e) => void chooseModel(project.id, e.currentTarget.value)}>
                <option value="">Same as Chat (Tamma) in Settings</option>
                {#each choices as c (c.key)}
                  <option value={keyOf(c)}>{c.accountLabel} · {c.model || "Default model"}</option>
                {/each}
              </select>
            {/if}
            {#if project.registered}
              <button onclick={() => { editing=project.id; name=project.name; }}>Rename</button>
              <button onclick={() => void change({op:"project_remove",project_id:project.id})}>Remove</button>
            {/if}
          {/if}
          {#if project.branch}<span class="shrink-0 truncate font-mono text-xs text-faint">{project.branch}</span>{/if}
          {#if project.registered}
            {@const h = daemon.state.repoHygiene[project.id]}
            {@const meta = h ? HYGIENE[h.outcome] : undefined}
            <div class="flex basis-full items-center gap-2 text-xs" data-testid="repo-hygiene-{project.id}" data-outcome={h?.outcome ?? "none"}>
              <span class="text-muted">{i18n.t("hygiene.title")}</span>
              {#if meta}<span class="chip !h-5 text-2xs {meta.cls}" data-testid="repo-hygiene-chip">{i18n.t(meta.key)}</span>{/if}
              {#if h && (h.trackedSecret > 0 || h.secretToReplace > 0)}
                <span class="min-w-0 flex-1 truncate font-medium text-danger">{i18n.t("hygiene.secretTracked")}</span>
              {:else if h && h.outcome === "fixed"}
                <span class="min-w-0 flex-1 truncate text-muted">{i18n.t("hygiene.fixedLine", { rules: h.rulesAdded, files: h.filesUntracked })}</span>
              {:else if h && h.outcome === "needs-you"}
                <span class="min-w-0 flex-1 truncate text-muted">{i18n.t("hygiene.gaps", { secret: h.secret, generated: h.generated, local: h.local })}</span>
              {:else}<span class="flex-1"></span>{/if}
              {#if h?.workflowId}
                {@const wfId = h.workflowId}
                <button type="button" class="text-xs" onclick={() => (showing = showing === wfId ? null : wfId)}>{i18n.t(showing === wfId ? "hygiene.hideChanges" : "hygiene.showChanges")}</button>
              {/if}
              {#if h && h.secretToReplace > 0}
                <button type="button" class="text-xs" disabled={!daemon.isLive} onclick={() => void markReplaced(project.id)}>{i18n.t("hygiene.replaced")}</button>
              {/if}
              <button type="button" class="text-xs" disabled={!daemon.isLive} onclick={() => void checkNow(project.id)}>{i18n.t("hygiene.run")}</button>
            </div>
            {#if h && (h.trackedSecret > 0 || h.secretToReplace > 0)}<p class="basis-full text-xs text-muted" data-testid="repo-hygiene-warning">{i18n.t("hygiene.secretTrackedWarning")}</p>{/if}
            {#if h?.workflowId && showing === h.workflowId}<div class="basis-full"><RepoHygieneChanges workflowId={h.workflowId} /></div>{/if}
          {/if}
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
