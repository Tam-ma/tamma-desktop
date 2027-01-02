<!--
  Settings → Projects: the repositories Tamma knows about and the
  working copies it has created. `show` picks one list (Settings shows them as
  separate pages); without it both render.
-->
<script lang="ts">
  import { plainText } from "../../text-entry";
  import { thisComputer } from "../../shell/add-project-target.svelte";
  import { addProjectError } from "../../shell/new-project.svelte";
  import { openExternal } from "../../shell/open-external";
  import { i18n } from "../../i18n/i18n.svelte";
  import { formatWorktreeSize, groupWorktreesByProject, normalizeWorktrees, shortWorktreeBranch } from "../../inspect/pr";
  import { untrack } from "svelte";
  import { daemon } from "../../stores/daemon.svelte";
  import { modelChoices, type ModelChoice } from "../../config/settings-routing";
  import type { MessageKey } from "../../i18n/catalog.en";
  import GitPrograms from "./GitPrograms.svelte";
  import ProjectClaudeExtensions from "./ProjectClaudeExtensions.svelte";
  import ProjectRepos from "./ProjectRepos.svelte";
  import RepoHygieneChanges from "./RepoHygieneChanges.svelte";
  import ProjectsRootSetting from "./ProjectsRootSetting.svelte";
  import { secretHookLine, type SecretHookStatus } from "../../stores/secret-hook";
  import ToolInstallHelp from "../tools/ToolInstallHelp.svelte";
  import { missingToolFromError, type SystemToolId } from "../../tools/install-links";

  let { show = undefined }: { show?: "projects" | "worktrees" } = $props();

  let editing = $state<string|null>(null);
  let name = $state("");
  let error = $state("");
  let missingTool = $state<SystemToolId | null>(null);
  let warning = $state("");
  async function change(op: import("../../ipc/daemon-ops").DaemonOp) {
    error = "";
    missingTool = null;
    try {
      await daemon.call(op);
      editing = null;
    } catch(e) { error = e instanceof Error ? e.message : String(e); }
  }

  async function pickProject() {
    const { notice } = await thisComputer.pickFolder();
    warning = notice?.level === "info" ? notice.message : "";
    error = notice?.level === "error" ? notice.message : "";
    missingTool = notice?.level === "error" ? (notice.missingTool ?? null) : null;
  }

  const worktrees = $derived(show !== "projects" && daemon.connection.phase === "connected"
    ? daemon.request("daemon_call", { op: { op: "worktree_list", include_status: true } }).then(normalizeWorktrees)
    : Promise.resolve([]));
  const projects = $derived(daemon.state.projects.filter((project) => !project.scratch));

  // Each project can chat with its own model; "" follows the model chosen for chat in Settings.
  let choices = $state<ModelChoice[]>([]);
  let chosen = $state<Record<string, string>>({});
  const keyOf = (e: {instance_id: string; model: string}) => `${e.instance_id}\u0000${e.model}`;
  let modelBusy = $state<Record<string, boolean>>({});
  // A per-project generation: each readback or change bumps it, and an answer that comes back
  // after a newer one started is dropped, so a slow read or an older change can't undo a newer one.
  const modelGeneration: Record<string, number> = {};
  const nextModelGeneration = (id: string) => (modelGeneration[id] = (modelGeneration[id] ?? 0) + 1);
  let choicesGeneration = 0;
  // Only a change to which projects are registered (not every status update) reads again.
  const registeredIds = $derived(projects.filter((p) => p.registered).map((p) => p.id).join("\n"));
  $effect(() => {
    if (daemon.connection.phase !== "connected") return;
    const ids = registeredIds.split("\n").filter(Boolean);
    if (!ids.length) return;
    const generation = ++choicesGeneration;
    void (async () => {
      try {
        const next = modelChoices(await daemon.call({op: "provider_account_list"}));
        if (generation !== choicesGeneration) return;
        choices = next;
      } catch {
        if (generation === choicesGeneration) choices = [];
        return;
      }
      for (const id of ids) {
        // A change in flight writes its own answer.
        if (modelBusy[id]) continue;
        const readGeneration = nextModelGeneration(id);
        let own: Awaited<ReturnType<typeof daemon.projectTammaModel>>;
        // A failed read leaves what is shown alone: it is not the same as "no project model".
        try { own = await daemon.projectTammaModel(id); } catch { continue; }
        if (modelGeneration[id] === readGeneration) chosen[id] = own ? keyOf(own) : "";
      }
    })();
  });
  // Jev reasoning per project (`project.jev_reasoning`): read from the daemon, which keeps it
  // in Tamma's own settings only. Consent and a key are still needed for Jev to answer.
  let jev = $state<Record<string, boolean>>({});
  let jevBusy = $state<Record<string, boolean>>({});
  let jevLoadError = $state<Record<string, string>>({});
  // A per-project request generation: each read or change bumps it, and an answer that comes
  // back after a newer read or change started is dropped, so it can't undo the newer one.
  const jevGeneration: Record<string, number> = {};
  const nextJevGeneration = (id: string) => (jevGeneration[id] = (jevGeneration[id] ?? 0) + 1);
  const message = (e: unknown) => (e instanceof Error ? e.message : String(e));
  async function loadJev(id: string) {
    const generation = nextJevGeneration(id);
    try {
      const on = await daemon.projectJevReasoning(id);
      if (jevGeneration[id] !== generation) return;
      jev[id] = on;
      delete jevLoadError[id];
    } catch (e) {
      if (jevGeneration[id] === generation) jevLoadError[id] = message(e);
    }
  }
  // Only a change to which projects are registered (not every status update) reads again; so
  // does the daemon recording a change, from Settings or `tamma unattended jev-reasoning`.
  $effect(() => {
    if (show === "worktrees" || daemon.connection.phase !== "connected") return;
    for (const id of registeredIds.split("\n").filter(Boolean)) {
      void daemon.state.jevReasoningRevision[id];
      untrack(() => void loadJev(id));
    }
  });
  async function setJev(projectId: string, input: HTMLInputElement) {
    error = "";
    const generation = nextJevGeneration(projectId);
    jevBusy[projectId] = true;
    try {
      const on = await daemon.setProjectJevReasoning(projectId, input.checked);
      if (jevGeneration[projectId] === generation) jev[projectId] = on;
    } catch (e) { error = message(e); }
    finally {
      delete jevBusy[projectId];
      // Show what is in effect, also when the change was refused.
      input.checked = jev[projectId] === true;
    }
  }
  // The pre-commit secret check: one global switch, and each project's own. The daemon answers
  // states and reason codes only. Adding a project installs it in the background, so a project
  // without a state yet is read again shortly.
  let hooks = $state<SecretHookStatus | null>(null);
  let hooksError = $state("");
  let hooksBusy = $state(false);
  let hooksGeneration = 0;
  let hooksRetry: ReturnType<typeof setTimeout> | undefined;
  const hookProjects = $derived(projects.filter((p) => p.registered)
    .map((p) => `${p.id}\0${p.git}`).join("\n"));
  async function loadHooks(retries = 5) {
    const generation = ++hooksGeneration;
    clearTimeout(hooksRetry);
    try {
      const next = await daemon.secretHookStatus();
      if (generation !== hooksGeneration) return;
      hooks = next;
      hooksError = "";
      const pending = projects.some((p) => {
        const state = next.projects[p.id]?.state;
        return p.registered && (!state || (p.git === true && state === "no-git"));
      });
      if (pending && retries > 0) hooksRetry = setTimeout(() => void loadHooks(retries - 1), 1000);
    } catch (e) {
      if (generation === hooksGeneration) hooksError = message(e);
    }
  }
  $effect(() => {
    if (show === "worktrees" || daemon.connection.phase !== "connected") return;
    void hookProjects;
    untrack(() => void loadHooks());
    return () => clearTimeout(hooksRetry);
  });
  async function changeHooks(run: () => Promise<SecretHookStatus>) {
    error = "";
    const generation = ++hooksGeneration;
    hooksBusy = true;
    try {
      const next = await run();
      if (generation === hooksGeneration) hooks = next;
    } catch (e) {
      error = message(e);
    } finally {
      hooksBusy = false;
    }
  }
  async function setGlobalHook(input: HTMLInputElement) {
    await changeHooks(() => daemon.setSecretHook(input.checked));
    // Show what is in effect, also when the change was refused.
    input.checked = hooks?.enabled ?? true;
  }
  async function setProjectHook(projectId: string, input: HTMLInputElement) {
    await changeHooks(() => daemon.setProjectSecretHook(projectId, input.checked));
    input.checked = hooks?.projects[projectId]?.enabled ?? hooks?.enabled ?? true;
  }
  // Git per project: read from the folder for a project Tamma hasn't said about yet, so
  // "Make this a Git repo" shows only for a project without Git.
  $effect(() => {
    if (show === "worktrees" || daemon.connection.phase !== "connected") return;
    for (const p of projects.filter((p) => p.registered && p.git === undefined)) {
      const id = p.id;
      untrack(() => void daemon.projectGitStatus(id).catch(() => {}));
    }
  });
  let gitBusy = $state<Record<string, boolean>>({});
  /** "Make this a Git repo": the person's own click, so `git init` runs without asking. */
  async function makeGitRepo(projectId: string, projectName: string) {
    if (gitBusy[projectId]) return;
    error = "";
    missingTool = null;
    warning = "";
    gitBusy[projectId] = true;
    try {
      const identity = await daemon.makeProjectGitRepo(projectId);
      warning = identity ?? i18n.t("project.git.init.done", { name: projectName });
    } catch (e) {
      error = addProjectError(e);
      missingTool = missingToolFromError(e);
    } finally {
      delete gitBusy[projectId];
    }
  }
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

  async function chooseModel(projectId: string, select: HTMLSelectElement) {
    if (modelBusy[projectId]) return;
    error = "";
    const key = select.value;
    const choice = choices.find((c) => keyOf(c) === key);
    const generation = nextModelGeneration(projectId);
    modelBusy[projectId] = true;
    try {
      await daemon.setProjectTammaModel(projectId, choice ? {instance_id: choice.instance_id, model: choice.model} : null);
      if (modelGeneration[projectId] === generation) chosen[projectId] = key;
    } catch (e) {
      if (modelGeneration[projectId] !== generation) return;
      error = e instanceof Error ? e.message : String(e);
      // The daemon kept the previous model; `chosen` did not change, so Svelte will not
      // rewrite the select on its own; put the confirmed choice back.
      select.value = chosen[projectId] ?? "";
    } finally {
      delete modelBusy[projectId];
    }
  }
</script>

<section class="mx-auto flex max-w-[44rem] flex-col gap-4 {show === undefined ? 'p-6' : 'px-6 pb-6'}" data-testid="projects-settings">
  {#if show === undefined}<h2 class="text-base font-semibold">Projects &amp; Worktrees</h2>{/if}
  {#if show !== "worktrees"}
    {#if show === undefined}<h3 class="text-[13px] font-semibold">Projects</h3>{/if}
    <button type="button" class="btn self-start" disabled={!daemon.isLive} onclick={() => void pickProject()} data-testid="projects-add">{i18n.t("project.add")}</button>
    <ProjectsRootSetting />
    <div class="flex flex-col gap-1 text-[13px]" data-testid="secret-hook-global">
      <label class="flex items-center gap-2">
        <input type="checkbox" role="switch" checked={hooks?.enabled ?? true} aria-checked={hooks?.enabled ?? true}
          disabled={!daemon.isLive || hooksBusy || hooks === null} aria-busy={hooks === null && !hooksError}
          aria-describedby="secret-hook-global-hint"
          onchange={(e) => void setGlobalHook(e.currentTarget)}
          data-testid="secret-hook-global-switch" />
        <span class="font-medium">{i18n.t("secretHook.global")}</span>
      </label>
      <p id="secret-hook-global-hint" class="text-xs text-faint">{i18n.t("secretHook.globalHint")}</p>
      {#if hooksError}<p role="alert" class="text-xs text-danger" data-testid="secret-hook-error">{i18n.t("secretHook.loadFailed", { reason: hooksError })}</p>{/if}
    </div>
    {#if warning}<p role="status" class="text-[13px]">{warning}</p>{/if}
    {#if error}<p role="alert" class="text-danger">{error}</p>{/if}
    {#if missingTool}<ToolInstallHelp tool={missingTool} compact />{/if}
    <ul class="card max-h-[32rem] divide-y divide-line overflow-y-auto text-[13px]" aria-label="Projects" data-testid="projects-list">
      {#each projects as project (project.id)}
        <li class="flex flex-wrap items-center justify-between gap-x-4 gap-y-1 px-4 py-2.5">
          {#if editing === project.id}
            <form class="flex gap-2" onsubmit={(e) => {e.preventDefault(); void change({op:"project_rename",project_id:project.id,name});}}>
              <input {...plainText} class="field" aria-label="Project name" maxlength="200" bind:value={name} data-testid="project-rename-input-{project.id}"/>
              <button class="btn" disabled={!name.trim()} data-testid="project-rename-save-{project.id}">Save</button>
              <button type="button" onclick={() => editing=null} data-testid="project-rename-cancel-{project.id}">Cancel</button>
            </form>
          {:else}
            <span class="min-w-0 flex-1 truncate font-medium">{project.name}</span>
            {#if project.registered && choices.length}
              <select class="field max-w-[14rem] text-xs" aria-label="Model Tamma uses in {project.name}" data-testid="project-tamma-model"
                disabled={modelBusy[project.id] === true}
                value={chosen[project.id] ?? ""} onchange={(e) => void chooseModel(project.id, e.currentTarget)}>
                <option value="">Same as {i18n.t("roles.orchestrator")} in AI accounts → Roles</option>
                {#each choices as c (c.key)}
                  <option value={keyOf(c)}>{c.accountLabel} · {c.model || "Default model"}</option>
                {/each}
              </select>
            {/if}
            {#if project.registered}
              <button onclick={() => { editing=project.id; name=project.name; }} data-testid="project-rename-{project.id}">Rename</button>
              <button onclick={() => void change({op:"project_remove",project_id:project.id})} data-testid="project-remove-{project.id}">Remove</button>
              {#if project.git === false}
                <button disabled={!daemon.isLive || gitBusy[project.id] === true} aria-busy={gitBusy[project.id] === true}
                  onclick={() => void makeGitRepo(project.id, project.name)} data-testid="project-git-init-{project.id}">
                  {gitBusy[project.id] ? i18n.t("project.git.init.busy") : i18n.t("project.git.init.action")}
                </button>
              {/if}
            {/if}
          {/if}
          {#if project.branch}<span class="shrink-0 truncate font-mono text-xs text-faint">{project.branch}</span>{/if}
          {#if project.registered}
            {@const h = daemon.state.repoHygiene[project.id]}
            {@const meta = h ? HYGIENE[h.outcome] : undefined}
            {@const cp = daemon.state.commitPush[project.id]}
            <div class="flex basis-full flex-wrap items-center gap-x-2 gap-y-0.5 text-xs" data-testid="project-jev-reasoning-row-{project.id}">
              <label class="flex items-center gap-2">
                <input type="checkbox" role="switch" checked={jev[project.id] === true} aria-checked={jev[project.id] === true}
                  disabled={!daemon.isLive || jevBusy[project.id] === true || jev[project.id] === undefined}
                  aria-busy={jev[project.id] === undefined && !jevLoadError[project.id]}
                  aria-label={i18n.t("project.jevReasoningLabel", { name: project.name })}
                  aria-describedby="project-jev-reasoning-hint-{project.id}"
                  onchange={(e) => void setJev(project.id, e.currentTarget)}
                  data-testid="project-jev-reasoning-{project.id}" />
                <span class="text-muted">{i18n.t("project.jevReasoning")}</span>
              </label>
              <span id="project-jev-reasoning-hint-{project.id}" class="text-faint">{i18n.t("project.jevReasoningHint")}</span>
              {#if jevLoadError[project.id]}
                <span role="alert" class="text-danger" data-testid="project-jev-reasoning-error-{project.id}">{i18n.t("project.jevReasoningLoadFailed", { reason: jevLoadError[project.id] ?? "" })}</span>
                <button type="button" class="text-xs" disabled={!daemon.isLive} aria-label={i18n.t("project.jevReasoningRetry", { name: project.name })}
                  onclick={() => void loadJev(project.id)} data-testid="project-jev-reasoning-retry-{project.id}">{i18n.t("project.jevReasoningRetryShort")}</button>
              {/if}
            </div>
            <ProjectClaudeExtensions projectId={project.id} />
            {#if project.git !== false}
              <GitPrograms projectId={project.id} />
              {@const hook = hooks?.projects[project.id]}
              {@const hookLine = secretHookLine(hook)}
              {@const hookOn = hook?.enabled ?? hooks?.enabled ?? true}
              <div class="flex basis-full flex-wrap items-center gap-x-2 gap-y-0.5 text-xs" data-testid="secret-hook-row-{project.id}" data-state={hook?.state ?? "none"}>
                <label class="flex items-center gap-2">
                  <input type="checkbox" role="switch" checked={hookOn} aria-checked={hookOn}
                    disabled={!daemon.isLive || hooksBusy || hooks === null}
                    aria-label={i18n.t("secretHook.projectLabel", { name: project.name })}
                    onchange={(e) => void setProjectHook(project.id, e.currentTarget)}
                    data-testid="secret-hook-{project.id}" />
                  <span class="text-muted">{i18n.t("secretHook.project")}</span>
                </label>
                {#if hookLine}<span class={hookLine.warn ? "text-warn" : "text-faint"} data-testid="secret-hook-state-{project.id}">{i18n.t(hookLine.key)}</span>{/if}
                {#if hook && hook.project !== null}
                  <button type="button" class="text-xs" disabled={!daemon.isLive || hooksBusy}
                    onclick={() => void changeHooks(() => daemon.setProjectSecretHook(project.id, null))}
                    data-testid="secret-hook-follow-{project.id}">{i18n.t("secretHook.followGlobal")}</button>
                {/if}
              </div>
            {/if}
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
                <button type="button" class="text-xs" onclick={() => (showing = showing === wfId ? null : wfId)} data-testid="repo-hygiene-changes-{project.id}">{i18n.t(showing === wfId ? "hygiene.hideChanges" : "hygiene.showChanges")}</button>
              {/if}
              {#if h && h.secretToReplace > 0}
                <button type="button" class="text-xs" disabled={!daemon.isLive} onclick={() => void markReplaced(project.id)} data-testid="repo-hygiene-replaced-{project.id}">{i18n.t("hygiene.replaced")}</button>
              {/if}
              <button type="button" class="text-xs" disabled={!daemon.isLive} onclick={() => void checkNow(project.id)} data-testid="repo-hygiene-run-{project.id}">{i18n.t("hygiene.run")}</button>
            </div>
            {#if h && (h.trackedSecret > 0 || h.secretToReplace > 0)}<p class="basis-full text-xs text-muted" data-testid="repo-hygiene-warning">{i18n.t("hygiene.secretTrackedWarning")}</p>{/if}
            {#if h?.workflowId && showing === h.workflowId}<div class="basis-full"><RepoHygieneChanges workflowId={h.workflowId} /></div>{/if}
            <div class="basis-full"><ProjectRepos projectId={project.id} /></div>
            {#if cp && (cp.outcome === "blocked-secret" || cp.outcome === "waiting-approval")}
              {@const blocked = cp.outcome === "blocked-secret"}
              <div class="flex basis-full items-center gap-2 text-xs" data-testid="commit-push-{project.id}" data-outcome={cp.outcome}>
                <span class="text-muted">{i18n.t("commitPush.title")}</span>
                <span class="chip !h-5 text-2xs {blocked ? 'text-danger' : 'text-warn'}" data-testid="commit-push-chip">{i18n.t(blocked ? "commitPush.blocked" : "commitPush.waiting")}</span>
                {#if blocked}
                  <span class="min-w-0 flex-1 truncate font-medium text-danger">{i18n.t("commitPush.blockedLine")}</span>
                  <button type="button" class="text-xs" disabled={!daemon.isLive} onclick={() => void checkNow(project.id)} data-testid="commit-push-check-{project.id}">{i18n.t("commitPush.check")}</button>
                {:else}
                  <span class="min-w-0 flex-1 truncate text-muted">{cp.push && cp.files === 0 ? i18n.t("commitPush.waitingPushLine") : i18n.t("commitPush.waitingLine", { files: cp.files })}</span>
                {/if}
              </div>
              {#if blocked}<p class="basis-full text-xs text-muted" data-testid="commit-push-warning">{i18n.t("commitPush.blockedHelp")}</p>{/if}
            {/if}
          {/if}
        </li>
      {:else}<li class="px-4 py-3 text-muted">No registered projects.</li>{/each}
    </ul>
  {/if}
  {#if show !== "projects"}
    {#if show === undefined}<h3 class="text-[13px] font-semibold">Worktrees</h3>{/if}
    {#await worktrees}<p class="text-[13px] text-muted">{i18n.t("worktrees.loading")}</p>
    {:then rows}
      {@const groups = groupWorktreesByProject(rows, projects, i18n.t("worktrees.unassigned"))}
      <div class="flex flex-col gap-3" aria-label="Worktrees" data-testid="worktrees-list">
        {#each groups as group (group.key)}
          <div class="flex flex-col gap-1.5" data-testid="worktree-group-{group.key}">
            <h4 class="text-xs font-semibold text-muted">{group.label}</h4>
            <ul class="card max-h-[32rem] divide-y divide-line overflow-y-auto text-[13px]" aria-label={group.label}>
              {#each group.rows as row (row.id)}
                {@const sizeLabel = formatWorktreeSize(row.sizeBytes, row.sizeApproximate)}
                {@const branchLabel = shortWorktreeBranch(row.branch) || i18n.t("worktrees.detached")}
                <li class="flex flex-wrap items-center justify-between gap-x-4 gap-y-1 px-4 py-2.5" data-testid="worktree-row-{row.id}">
                  <span class="flex min-w-0 flex-1 items-center gap-2">
                    {#if row.dirty === true}
                      <span class="h-2 w-2 shrink-0 rounded-full bg-warn" title={i18n.t("worktrees.dirty")} aria-label={i18n.t("worktrees.dirty")} data-testid="worktree-dirty-dot"></span>
                    {:else if row.dirty === false}
                      <span class="h-2 w-2 shrink-0 rounded-full bg-ok/60" title={i18n.t("worktrees.clean")} aria-label={i18n.t("worktrees.clean")} data-testid="worktree-clean-dot"></span>
                    {/if}
                    <span class="min-w-0 truncate font-mono text-xs">{branchLabel}</span>
                  </span>
                  <span class="flex shrink-0 flex-wrap items-center gap-2 font-mono text-xs text-muted tabular-nums">
                    {#if row.ahead !== null || row.behind !== null}
                      <span title={i18n.t("worktrees.aheadBehind", { ahead: row.ahead ?? 0, behind: row.behind ?? 0 })} data-testid="worktree-ahead-behind">↑{row.ahead ?? 0} ↓{row.behind ?? 0}</span>
                    {/if}
                    {#if sizeLabel}
                      <span class="text-faint" data-testid="worktree-size">{sizeLabel}</span>
                    {/if}
                    {#if row.runId}
                      <span class="chip !h-5 text-2xs" data-testid="worktree-run">{i18n.t("worktrees.run", { id: row.runId })}</span>
                    {:else if row.threadId}
                      <span class="chip !h-5 text-2xs" data-testid="worktree-thread">{i18n.t("worktrees.thread", { id: row.threadId })}</span>
                    {/if}
                    {#if row.prNumber !== null}
                      {#if row.prUrl && /^https?:\/\//.test(row.prUrl)}
                        <button type="button" class="chip !h-5 text-2xs text-accent hover:underline" data-testid="worktree-pr" onclick={() => void openExternal(row.prUrl!)}>{i18n.t("worktrees.pr", { number: row.prNumber })}</button>
                      {:else}
                        <span class="chip !h-5 text-2xs" data-testid="worktree-pr">{i18n.t("worktrees.pr", { number: row.prNumber })}</span>
                      {/if}
                    {/if}
                  </span>
                </li>
              {/each}
            </ul>
          </div>
        {:else}
          <div class="card px-4 py-3 text-[13px] text-muted">{i18n.t("worktrees.empty")}</div>
        {/each}
      </div>
    {:catch worktreeErr}
      {@const wtMissing = missingToolFromError(worktreeErr)}
      <div class="flex flex-col gap-2">
        <p class="text-[13px] text-muted">{i18n.t("worktrees.unavailable")}</p>
        {#if wtMissing}<ToolInstallHelp tool={wtMissing} compact />{/if}
      </div>
    {/await}
  {/if}
</section>
