<!--
  Add project: a local folder (dialog, drop or typed path), a new project, a clone from a
  connected GitHub or GitLab account, a pasted Git URL, or no project at all (the scratch
  thread). Every option that makes a folder ends in `addProjectFromPath`, the same checks as a
  typed path. Used in the empty states and in the Add project dialog.
-->
<script lang="ts">
  import { onDestroy } from "svelte";
  import { i18n } from "../../i18n/i18n.svelte";
  import type { MessageKey } from "../../i18n/catalog.en";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import type { AddProjectResult } from "../../shell/add-project";
  import { addProjectTargets, THIS_COMPUTER, type AddProjectTarget, type CloneHost } from "../../shell/add-project-target.svelte";
  import {
    ADD_PROJECT_OPTIONS, addProjectError, checkGitUrl, cloneIntoProjects, cloneProgress, createNewProject,
    filterRepos, projectNameError, repoCloneUrl, startWithoutProject, type AddOutcome, type AddProjectOption,
  } from "../../shell/new-project.svelte";
  import { missingToolFromError, type SystemToolId } from "../../tools/install-links";
  import ToolInstallHelp from "../tools/ToolInstallHelp.svelte";

  let { initial = "folder", initialTarget = THIS_COMPUTER, ondone = undefined }:
    { initial?: AddProjectOption; initialTarget?: string; ondone?: () => void } = $props();

  const uid = $props.id();
  // svelte-ignore state_referenced_locally
  let option = $state<AddProjectOption>(initial);
  // The computer every step runs on. The selector shows only when there is more than one.
  // svelte-ignore state_referenced_locally
  let targetId = $state(initialTarget);
  const target = $derived(addProjectTargets.get(targetId));
  /** Settings and Connectors open on this computer, so their links show only for it. */
  const local = $derived(target.id === THIS_COMPUTER);
  /** Set once the prompt is gone: late answers then change nothing. */
  let destroyed = false;
  const OPTION_LABELS: Record<AddProjectOption, MessageKey> = {
    folder: "project.option.folder", new: "project.option.new", host: "project.option.host", url: "project.option.url",
  };

  // -- Local folder: a typed or pasted path goes through the same checks as the dialog's folder.
  let path = $state("");
  let error = $state("");
  let missingTool = $state<SystemToolId | null>(null);
  let busy = $state(false);

  /**
   * Shows how adding ended; true only when the project was added (the dialog then closes).
   * A cancel or an error keeps the dialog open with what was typed.
   */
  function finish(outcome: AddOutcome): boolean {
    if (destroyed) return false;
    if (outcome.kind === "error") {
      error = outcome.message;
      missingTool = outcome.missingTool ?? null;
      return false;
    }
    if (outcome.kind === "cancelled") return false;
    if (outcome.notice) ui.notice = outcome.notice;
    ondone?.();
    return true;
  }

  function folderOutcome({ added, notice }: AddProjectResult): AddOutcome {
    if (notice?.level === "error") {
      return {
        kind: "error",
        message: notice.message,
        ...(notice.missingTool ? { missingTool: notice.missingTool } : {}),
      };
    }
    if (!added) return { kind: "cancelled" };
    return notice ? { kind: "added", notice } : { kind: "added" };
  }

  async function addTyped(event: SubmitEvent) {
    event.preventDefault();
    if (busy) return;
    busy = true;
    error = "";
    missingTool = null;
    try {
      if (finish(folderOutcome(await target.addFolder(path)))) path = "";
    } finally {
      busy = false;
    }
  }

  async function addFromDialog() {
    if (busy) return;
    busy = true;
    error = "";
    missingTool = null;
    try {
      finish(folderOutcome(await target.pickFolder()));
    } finally {
      busy = false;
    }
  }

  // -- The projects root, shown under New project and the clone options.
  let root = $state("");
  $effect(() => {
    const t = target;
    if (option === "folder" || !daemon.isLive) return;
    t.projectsRoot().then((r) => { if (t === target) root = r.path; }, () => (root = ""));
  });

  function openSettings(section: "git" | "connectors", page: string) {
    ui.showSettings(section, page);
    ondone?.();
  }

  // -- Previews: "Creates <path>" / "Clones into <path>", checked by the native host.
  let preview = $state("");
  let previewError = $state("");
  let previewMissingTool = $state<SystemToolId | null>(null);
  let previewSeq = 0;
  function runPreview(request: () => Promise<{ path: string }>) {
    const seq = ++previewSeq;
    request().then(
      (r) => { if (seq === previewSeq) { preview = r.path; previewError = ""; previewMissingTool = null; } },
      (e) => { if (seq === previewSeq) { preview = ""; previewError = addProjectError(e); previewMissingTool = missingToolFromError(e); } },
    );
  }
  function clearPreview() {
    previewSeq += 1;
    preview = "";
    previewError = "";
    previewMissingTool = null;
  }

  // -- New project
  let name = $state("");
  /** "Make it a Git repo": off unless the person ticks it (Tamma never makes one on its own). */
  let makeGit = $state(false);
  const nameKey = $derived(name.trim() ? projectNameError(name) : null);
  $effect(() => {
    if (option !== "new") return;
    const n = name;
    const on = target;
    if (!n.trim() || projectNameError(n) || !daemon.isLive) return clearPreview();
    const t = setTimeout(() => runPreview(() => on.previewNew(n)), 120);
    return () => clearTimeout(t);
  });

  async function create(event: SubmitEvent) {
    event.preventDefault();
    const key = projectNameError(name);
    if (key) { error = i18n.t(key); return; }
    if (busy) return;
    busy = true;
    error = "";
    missingTool = null;
    try {
      if (finish(await createNewProject(name, target, { git: makeGit }))) {
        name = "";
        makeGit = false;
      }
    } finally {
      busy = false;
    }
  }

  // -- Clone (a Git URL, or a repository of a connected host), with progress and Cancel.
  /** The running clone and the computer it runs on, so Cancel reaches that computer. */
  let active = $state<{ id: string; target: AddProjectTarget } | null>(null);
  const progress = $derived(active ? cloneProgress.byRequest[active.id] : undefined);
  const progressText = $derived(progress
    ? progress.percent === null
      ? `${i18n.t(`project.clone.phase.${progress.phase}`)}…`
      : i18n.t("project.clone.percent", { phase: i18n.t(`project.clone.phase.${progress.phase}`), percent: progress.percent })
    : i18n.t("project.clone.phase.connecting") + "…");

  async function clone(url: string): Promise<boolean> {
    if (busy) return false;
    busy = true;
    error = "";
    missingTool = null;
    const run = { id: crypto.randomUUID(), target };
    active = run;
    try {
      return finish(await cloneIntoProjects(url, run.id, run.target));
    } finally {
      if (!destroyed) {
        active = null;
        busy = false;
      }
    }
  }

  function cancel() {
    if (active) void active.target.cancelClone(active.id);
  }
  onDestroy(() => {
    cancel();
    destroyed = true;
  });

  // -- Git URL
  let url = $state("");
  const urlCheck = $derived(url.trim() ? checkGitUrl(url) : null);
  $effect(() => {
    if (option !== "url") return;
    const u = url;
    const on = target;
    if (!checkGitUrl(u).ok || !daemon.isLive) return clearPreview();
    const t = setTimeout(() => runPreview(() => on.previewClone(u)), 120);
    return () => clearTimeout(t);
  });

  async function cloneUrl(event: SubmitEvent) {
    event.preventDefault();
    const check = checkGitUrl(url);
    if (!check.ok) { error = i18n.t(check.error); return; }
    if (await clone(url)) url = "";
  }

  // -- From a connected host
  let hosts = $state<CloneHost[] | null>(null);
  let hostsFor = "";
  /** Bumped by "Try again" to read the accounts again. */
  let hostsReload = $state(0);
  let hostsFailed = $state(false);
  let accountId = $state("");
  let repos = $state<string[] | null>(null);
  let reposFailed = $state(false);
  let search = $state("");
  let repo = $state("");
  const host = $derived(hosts?.find((h) => h.accountId === accountId) ?? null);
  const shown = $derived(filterRepos(repos ?? [], search).slice(0, 50));

  $effect(() => {
    const on = target;
    void hostsReload;
    if (option !== "host" || !daemon.isLive || hostsFor === on.id) return;
    hostsFor = on.id;
    hosts = null;
    hostsFailed = false;
    accountId = "";
    on.cloneHosts().then(
      (list) => { if (hostsFor === on.id) { hosts = list; accountId = list[0]?.accountId ?? ""; } },
      // A failed read is tried again on the next visit or with "Try again".
      () => { if (hostsFor === on.id) { hosts = []; hostsFailed = true; hostsFor = ""; } },
    );
  });
  $effect(() => {
    const id = accountId;
    const on = target;
    repos = null;
    reposFailed = false;
    repo = "";
    if (option !== "host" || !id) return;
    let live = true;
    on.hostRepos(id).then(
      (list) => { if (live) repos = list; },
      () => { if (live) { repos = []; reposFailed = true; } },
    );
    return () => { live = false; };
  });
  $effect(() => {
    if (option !== "host") return;
    const h = host;
    const r = repo;
    if (!h || !r || !daemon.isLive) return clearPreview();
    const on = target;
    runPreview(() => on.previewClone(repoCloneUrl(h.host, r)));
  });

  async function cloneRepo(event: SubmitEvent) {
    event.preventDefault();
    if (!host || !repo) return;
    if (await clone(repoCloneUrl(host.host, repo))) repo = "";
  }

  function chooseTarget(next: string) {
    if (busy) return;
    targetId = next;
    error = "";
    missingTool = null;
    clearPreview();
  }

  function choose(next: AddProjectOption) {
    if (busy) return;
    option = next;
    error = "";
    missingTool = null;
    clearPreview();
  }

  const fieldError = $derived(error || (option === "new" && nameKey ? i18n.t(nameKey) : "")
    || (option === "url" && urlCheck && !urlCheck.ok ? i18n.t(urlCheck.error) : "") || previewError);
  const activeMissingTool = $derived(missingTool ?? previewMissingTool);
</script>

<div class="flex w-full flex-col items-center gap-3 py-3" data-testid="add-project-options" data-option={option} data-target={target.id}>
  {#if addProjectTargets.list.length > 1}
    <label class="flex items-center gap-2 text-xs text-muted">
      {i18n.t("project.target.label")}
      <select class="field !h-8 text-xs" value={target.id} disabled={busy} onchange={(e) => chooseTarget(e.currentTarget.value)} data-testid="add-project-target">
        {#each addProjectTargets.list as t (t.id)}
          <option value={t.id}>{t.label()}</option>
        {/each}
      </select>
    </label>
  {/if}
  <div class="flex flex-wrap justify-center gap-1" role="group" aria-label={i18n.t("project.options.label")}>
    {#each ADD_PROJECT_OPTIONS as o (o)}
      <button type="button" class="chip {option === o ? 'border-accent text-accent' : ''}" aria-pressed={option === o}
        disabled={busy && option !== o} onclick={() => choose(o)} data-testid="add-project-tab-{o}">{i18n.t(OPTION_LABELS[o])}</button>
    {/each}
  </div>

  {#if option === "folder"}
    <button class="btn btn-primary" disabled={!daemon.isLive || busy} onclick={() => void addFromDialog()} data-testid="add-project-prompt">{i18n.t("project.folder")}</button>
    <p class="text-xs text-muted">{i18n.t("project.drop")}</p>
    <form class="flex w-full max-w-sm flex-col gap-1" onsubmit={addTyped} data-testid="add-project-path-form">
      <label class="text-xs text-muted" for="{uid}-path">{i18n.t("project.path.label")}</label>
      <div class="flex gap-1.5">
        <input id="{uid}-path" class="field !h-8 min-w-0 flex-1 font-mono text-xs" type="text" dir="ltr" autocomplete="off" spellcheck="false"
          placeholder={i18n.t("project.path.placeholder")}
          aria-invalid={error ? "true" : undefined} aria-describedby={error ? `${uid}-error` : undefined}
          bind:value={path} oninput={() => { error = ""; missingTool = null; }} disabled={!daemon.isLive} data-testid="add-project-path" />
        <button type="submit" class="btn !h-8" disabled={!daemon.isLive || busy || !path.trim()} data-testid="add-project-path-submit">{i18n.t("project.path.add")}</button>
      </div>
      {#if error}<p id="{uid}-error" class="text-xs text-danger" role="alert" data-testid="add-project-path-error">{error}</p>{/if}
      {#if activeMissingTool}<ToolInstallHelp tool={activeMissingTool} compact />{/if}
    </form>
  {:else if option === "new"}
    <form class="flex w-full max-w-sm flex-col gap-1" onsubmit={create} data-testid="add-project-new-form">
      <label class="text-xs text-muted" for="{uid}-name">{i18n.t("project.new.label")}</label>
      <div class="flex gap-1.5">
        <input id="{uid}-name" class="field !h-8 min-w-0 flex-1 text-xs" type="text" autocomplete="off" spellcheck="false"
          placeholder={i18n.t("project.new.placeholder")}
          aria-invalid={fieldError ? "true" : undefined} aria-describedby={fieldError ? `${uid}-error` : preview ? `${uid}-preview` : undefined}
          bind:value={name} oninput={() => { error = ""; missingTool = null; }} disabled={!daemon.isLive || busy} data-testid="add-project-new-name" />
        <button type="submit" class="btn btn-primary !h-8" disabled={!daemon.isLive || busy || !name.trim() || !!nameKey} data-testid="add-project-new-submit">
          {busy ? i18n.t("project.new.busy") : i18n.t("project.new.submit")}
        </button>
      </div>
      {#if fieldError}
        <p id="{uid}-error" class="text-xs text-danger" role="alert" data-testid="add-project-new-error">{fieldError}</p>
        {#if activeMissingTool}<ToolInstallHelp tool={activeMissingTool} compact />{/if}
      {:else if preview}
        <p id="{uid}-preview" class="truncate text-xs text-muted" data-testid="add-project-new-preview">{i18n.t("project.new.preview", { path: preview })}</p>
      {/if}
      <label class="mt-1 flex items-center gap-2 text-xs">
        <input type="checkbox" bind:checked={makeGit} disabled={!daemon.isLive || busy}
          aria-describedby="{uid}-git-hint" data-testid="add-project-new-git" />
        <span>{i18n.t("project.git.init.option")}</span>
      </label>
      <p id="{uid}-git-hint" class="text-xs text-faint">{i18n.t("project.git.init.optionHint")}</p>
    </form>
  {:else if option === "url"}
    <form class="flex w-full max-w-md flex-col gap-1" onsubmit={cloneUrl} data-testid="add-project-url-form">
      <label class="text-xs text-muted" for="{uid}-url">{i18n.t("project.url.label")}</label>
      <div class="flex gap-1.5">
        <input id="{uid}-url" class="field !h-8 min-w-0 flex-1 font-mono text-xs" type="text" dir="ltr" autocomplete="off" spellcheck="false"
          placeholder={i18n.t("project.url.placeholder")}
          aria-invalid={fieldError ? "true" : undefined} aria-describedby={fieldError ? `${uid}-error` : preview ? `${uid}-preview` : undefined}
          bind:value={url} oninput={() => { error = ""; missingTool = null; }} disabled={!daemon.isLive || busy} data-testid="add-project-url" />
        <button type="submit" class="btn btn-primary !h-8" disabled={!daemon.isLive || busy || !urlCheck?.ok} data-testid="add-project-url-submit">{i18n.t("project.url.submit")}</button>
      </div>
      {#if fieldError}
        <p id="{uid}-error" class="text-xs text-danger" role="alert" data-testid="add-project-url-error">{fieldError}</p>
        {#if activeMissingTool}<ToolInstallHelp tool={activeMissingTool} compact />{/if}
      {:else if preview && !busy}
        <p id="{uid}-preview" class="truncate text-xs text-muted" data-testid="add-project-url-preview">{i18n.t("project.url.preview", { path: preview })}</p>
      {/if}
    </form>
  {:else}
    <form class="flex w-full max-w-md flex-col gap-2" onsubmit={cloneRepo} data-testid="add-project-host-form">
      {#if hosts === null}
        <p class="text-xs text-muted" role="status">{i18n.t("project.host.loading")}</p>
      {:else if hosts.length === 0}
        <p class="text-xs text-muted" data-testid="add-project-host-none">{hostsFailed ? i18n.t("project.host.loadFailed") : i18n.t("project.host.none")}</p>
        {#if hostsFailed}
          <button type="button" class="btn btn-sm self-center" onclick={() => (hostsReload += 1)} data-testid="add-project-host-retry">{i18n.t("project.host.retry")}</button>
        {:else if local}
          <button type="button" class="btn btn-sm self-center" onclick={() => openSettings("connectors", "main")} data-testid="add-project-host-connect">{i18n.t("project.host.connect")}</button>
        {/if}
      {:else}
        <div class="flex flex-col gap-1">
          <label class="text-xs text-muted" for="{uid}-host">{i18n.t("project.host.label")}</label>
          <select id="{uid}-host" class="field !h-8 text-xs" bind:value={accountId} disabled={busy} data-testid="add-project-host-select">
            {#each hosts as h (h.accountId)}
              <option value={h.accountId}>{h.label}</option>
            {/each}
          </select>
        </div>
        <div class="flex flex-col gap-1">
          <label class="text-xs text-muted" for="{uid}-search">{i18n.t("project.host.search")}</label>
          <input id="{uid}-search" class="field !h-8 text-xs" type="search" dir="ltr" autocomplete="off" spellcheck="false"
            bind:value={search} disabled={busy || repos === null} data-testid="add-project-host-search" />
        </div>
        {#if repos === null}
          <p class="text-xs text-muted" role="status">{i18n.t("project.host.loading")}</p>
        {:else if reposFailed}
          <p class="text-xs text-danger" role="alert" data-testid="add-project-host-error">{i18n.t("project.host.loadFailed")}</p>
        {:else if shown.length === 0}
          <p class="text-xs text-muted" data-testid="add-project-host-empty">{i18n.t("project.host.empty")}</p>
        {:else}
          <fieldset class="max-h-48 overflow-y-auto rounded-control border border-line p-1" data-testid="add-project-host-repos">
            <legend class="sr-only">{i18n.t("project.host.repos")}</legend>
            {#each shown as r (r)}
              <label class="flex cursor-pointer items-center gap-2 rounded-control px-2 py-1 text-xs hover:bg-hover {repo === r ? 'text-accent' : ''}">
                <input type="radio" name="{uid}-repo" value={r} bind:group={repo} disabled={busy} data-testid="add-project-host-repo" data-repo={r} />
                <span class="truncate font-mono" dir="ltr">{r}</span>
              </label>
            {/each}
          </fieldset>
        {/if}
        {#if host}<p class="text-2xs text-faint">{i18n.t("project.host.hint", { host: host.host })}</p>{/if}
        {#if fieldError}
          <p class="text-xs text-danger" role="alert" data-testid="add-project-host-clone-error">{fieldError}</p>
          {#if activeMissingTool}<ToolInstallHelp tool={activeMissingTool} compact />{/if}
        {:else if preview && !busy}
          <p class="truncate text-xs text-muted" data-testid="add-project-host-preview">{i18n.t("project.url.preview", { path: preview })}</p>
        {/if}
        <button type="submit" class="btn btn-primary !h-8 self-end" disabled={!daemon.isLive || busy || !repo || !!previewError} data-testid="add-project-host-submit">{i18n.t("project.url.submit")}</button>
      {/if}
    </form>
  {/if}

  {#if active}
    <div class="flex w-full max-w-md items-center gap-2" data-testid="add-project-clone-progress">
      <progress class="h-1.5 min-w-0 flex-1" max="100" value={progress?.percent ?? undefined} aria-label={progressText}></progress>
      <span class="shrink-0 text-xs text-muted" role="status" aria-live="polite">{progressText}</span>
      <button type="button" class="btn btn-sm" onclick={cancel} data-testid="add-project-clone-cancel">{i18n.t("project.clone.cancel")}</button>
    </div>
  {/if}

  {#if option !== "folder" && root}
    <p class="text-2xs text-faint" data-testid="add-project-root">
      <span class="font-mono" dir="ltr">{i18n.t("project.root.in", { path: root })}</span>
      {#if local}
        <button type="button" class="ms-1 underline hover:text-fg" onclick={() => openSettings("git", "projects")} data-testid="add-project-root-change">{i18n.t("project.root.change")}</button>
      {/if}
    </p>
  {/if}

  {#if daemon.scratch}
    <button type="button" class="btn-ghost btn btn-sm" title={i18n.t("project.scratch.hint")} disabled={busy}
      onclick={() => { if (startWithoutProject()) ondone?.(); }} data-testid="add-project-scratch">{i18n.t("project.scratch")}</button>
  {/if}
</div>
