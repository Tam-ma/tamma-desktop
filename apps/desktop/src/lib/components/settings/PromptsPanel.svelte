<!--
  Settings → Automation → Prompts: the prompt each kind of work starts from, by
  role and action, with where it comes from. The list has no prompt text;
  Edit asks for the one prompt's text. With no project picked, Edit
  writes your own copy on this computer and Reset removes it. With a project
  picked, both act on that project's edit, which Tamma keeps in its own
  settings (never in the repository) and which outranks yours.
-->
<script lang="ts">
  import { plainText } from "../../text-entry";
  import { untrack } from "svelte";
  import { i18n } from "../../i18n/i18n.svelte";
  import type { MessageKey } from "../../i18n/catalog.en";
  import { toTransportError } from "../../ipc/transport";
  import { daemon } from "../../stores/daemon.svelte";
  import {
    FALLBACK_KEY,
    SOURCE_KEY,
    STAGE_KEY,
    humanize,
    loadLibrary,
    parseDetail,
    parseEntry,
    PromptListError,
    replaceEntry,
    roles,
    stageEntries,
    type PromptEntry,
  } from "../../settings/prompts";
  import type { PromptScope } from "../../ipc/daemon-ops";

  const STEPS = "steps";

  let prompts = $state<PromptEntry[]>([]);
  let seq = $state<number | null>(null);
  let loading = $state(true);
  /** The last listing failed: Retry loads this scope again. */
  let loadFailed = $state(false);
  let error = $state<string | null>(null);
  let status = $state<string | null>(null);
  let view = $state<string>(STEPS);
  let repoPath = $state<string>("");
  let editing = $state<string | null>(null);
  /** The prompt whose text is being fetched for its editor. */
  let opening = $state<string | null>(null);
  /** The text the open editor started from. */
  let original = $state("");
  let draft = $state("");
  let busy = $state(false);
  let loadGeneration = 0;
  let openGeneration = 0;

  const projects = $derived(daemon.activeProjects.filter((p) => !!p.repoPath));
  const projectName = $derived(projects.find((p) => p.repoPath === repoPath)?.name ?? repoPath);
  /** Edits and resets act on the picked project's edit, or on yours. */
  const scope = $derived<PromptScope>(repoPath ? "project" : "user");
  const hasOverride = (p: PromptEntry) => (scope === "project" ? p.projectOverride : p.userOverride);
  const shown = $derived(view === STEPS ? stageEntries(prompts) : prompts.filter((p) => p.role === view));

  const ROLE_KEYS: Record<string, MessageKey> = {
    architect: "prompts.role.architect",
    developer: "prompts.role.developer",
    devops: "prompts.role.devops",
    product_owner: "prompts.role.product_owner",
    project_manager: "prompts.role.project_manager",
    scrum_master: "prompts.role.scrum_master",
    security: "prompts.role.security",
    senior_developer: "prompts.role.senior_developer",
    tech_writer: "prompts.role.tech_writer",
    tester: "prompts.role.tester",
    ux_designer: "prompts.role.ux_designer",
  };
  const roleName = (role: string) => (ROLE_KEYS[role] ? i18n.t(ROLE_KEYS[role]) : humanize(role));
  const id = (p: PromptEntry) => `${p.role}/${p.action}`;
  /** "Plan · Version 1": the steps that use it, then its library version. */
  const details = (p: PromptEntry) =>
    [
      ...p.stages.map((stage) => (STAGE_KEY[stage] ? i18n.t(STAGE_KEY[stage]) : stage)),
      ...(p.frontMatter.version !== undefined ? [i18n.t("prompts.version", { version: p.frontMatter.version })] : []),
    ].join(" · ");
  /** The daemon's and the list's own refusals in the person's language; anything else as it came. */
  const fail = (e: unknown) => {
    if (e instanceof PromptListError) {
      error = i18n.t(e.key);
      return;
    }
    const reason = toTransportError(e);
    error = reason.code === "PROMPT.TOO_LARGE" ? i18n.t("prompts.tooLarge") : reason.message;
  };

  async function load(path: string): Promise<void> {
    const generation = ++loadGeneration;
    const isCurrent = () => generation === loadGeneration && path === repoPath;
    loading = true;
    error = null;
    try {
      const where = path ? { repo_path: path } : {};
      const lib = await loadLibrary((after) => daemon.call({ op: "config_prompts", ...where, ...(after ? { after } : {}) }));
      if (!isCurrent()) return;
      prompts = lib.prompts;
      seq = lib.seq;
      loadFailed = false;
    } catch (e) {
      if (!isCurrent()) return;
      // The rows on screen belong to the scope before: never leave them under the new one.
      prompts = [];
      seq = null;
      loadFailed = true;
      fail(e);
    } finally {
      if (isCurrent()) loading = false;
    }
  }

  // Picking another project changes where Save and Reset write, so an open draft
  // (and the last message) belongs to the old scope: drop them, then reload.
  $effect(() => {
    const path = repoPath;
    untrack(() => {
      editing = null;
      opening = null;
      openGeneration++;
      original = "";
      draft = "";
      status = null;
      void load(path);
    });
  });

  async function startEdit(p: PromptEntry): Promise<void> {
    const generation = ++openGeneration;
    const path = repoPath;
    const isCurrent = () => generation === openGeneration && path === repoPath;
    editing = null;
    opening = id(p);
    status = null;
    error = null;
    try {
      const raw = await daemon.call({ op: "config_prompt", role: p.role, action: p.action, ...(path ? { repo_path: path } : {}) });
      if (!isCurrent()) return;
      const detail = parseDetail(raw);
      if (!detail || id(detail) !== id(p)) throw new Error(i18n.t("prompts.openFailed"));
      original = detail.body;
      draft = detail.body;
      editing = id(p);
    } catch (e) {
      if (isCurrent()) fail(e);
    } finally {
      if (isCurrent()) opening = null;
    }
  }

  function cancelEdit(): void {
    openGeneration++;
    opening = null;
    editing = null;
  }

  async function apply(p: PromptEntry, op: "config_prompt_set" | "config_prompt_reset"): Promise<void> {
    const generation = loadGeneration;
    const path = repoPath;
    const isCurrent = () => generation === loadGeneration && path === repoPath;
    // A prompt's text still on its way was read before this change: it must not open.
    openGeneration++;
    opening = null;
    busy = true;
    error = null;
    status = null;
    try {
      const where = path ? { repo_path: path, scope } : {};
      const raw =
        op === "config_prompt_set"
          ? await daemon.call({ op, role: p.role, action: p.action, body: draft, ...where })
          : await daemon.call({ op, role: p.role, action: p.action, ...where });
      if (!isCurrent()) return;
      const next = parseEntry(raw);
      if (!next || id(next) !== id(p)) {
        throw new Error(i18n.t("app.settingError"));
      }
      prompts = replaceEntry(prompts, next);
      editing = null;
      const name = `${roleName(p.role)} · ${p.action}`;
      status =
        op === "config_prompt_reset"
          ? i18n.t("prompts.resetDone", { name })
          : scope === "project"
            ? i18n.t("prompts.savedProject", { name, project: projectName })
            : i18n.t("prompts.saved", { name });
    } catch (e) {
      if (isCurrent()) fail(e);
    } finally {
      busy = false;
    }
  }
</script>

<div class="mx-auto flex max-w-[44rem] flex-col gap-3 px-6 pb-6" data-testid="settings-prompts">
  <p class="rounded-card bg-surface-2 px-4 py-3 text-xs leading-relaxed text-muted">{i18n.t("prompts.intro")}</p>

  <div class="flex flex-wrap items-center gap-3">
    <label class="flex items-center gap-2 text-xs">
      {i18n.t("prompts.show")}
      <select class="field text-xs" bind:value={view} data-testid="prompts-view">
        <option value={STEPS}>{i18n.t("prompts.view.steps")}</option>
        {#each roles(prompts) as role (role)}
          <option value={role}>{roleName(role)}</option>
        {/each}
      </select>
    </label>
    <label class="flex items-center gap-2 text-xs">
      {i18n.t("prompts.project")}
      <select class="field max-w-[14rem] text-xs" bind:value={repoPath} data-testid="prompts-project">
        <option value="">{i18n.t("prompts.project.none")}</option>
        {#each projects as project (project.id)}
          <option value={project.repoPath}>{project.name}</option>
        {/each}
      </select>
    </label>
  </div>
  {#if repoPath}
    <p class="px-1 text-2xs text-muted" data-testid="prompts-scope">{i18n.t("prompts.projectScope", { project: projectName })}</p>
  {/if}

  {#if loading}
    <p class="px-1 text-xs text-muted" role="status">{i18n.t("prompts.loading")}</p>
  {:else}
    <ul class="card divide-y divide-line" aria-label={i18n.t("prompts.page.label")}>
      {#each shown as p (p.key)}
        <li class="flex flex-col gap-2 px-4 py-3" data-testid="prompt-row" data-prompt={id(p)} data-source={p.source}>
          <div class="flex flex-wrap items-center justify-between gap-2">
            <div class="min-w-0">
              <p class="text-[13px] font-medium">
                {roleName(p.role)} <span class="font-mono text-xs text-muted" dir="ltr">{p.action}</span>
              </p>
              <p class="text-2xs text-faint">
                {details(p)}
              </p>
            </div>
            <div class="flex items-center gap-2">
              <span
                class="rounded-full px-2 py-0.5 text-2xs font-medium {p.source === 'builtin' ? 'bg-surface-2 text-muted' : 'bg-accent/15 text-accent'}"
                data-testid="prompt-source">{i18n.t(SOURCE_KEY[p.source])}</span>
              <button type="button" class="btn btn-sm" disabled={busy || opening === id(p)} onclick={() => void startEdit(p)} data-testid="prompt-edit">{i18n.t("prompts.edit")}</button>
              {#if hasOverride(p)}
                <button type="button" class="btn btn-sm" disabled={busy} onclick={() => void apply(p, "config_prompt_reset")} data-testid="prompt-reset">{i18n.t("prompts.reset")}</button>
              {/if}
            </div>
          </div>
          {#if p.fallback}
            <p class="text-2xs text-warn" data-testid="prompt-fallback" data-reason={p.fallback}>{i18n.t(FALLBACK_KEY[p.fallback])}</p>
          {/if}
          {#if p.source === "project"}
            <p class="text-2xs text-muted">{i18n.t("prompts.projectWins")}</p>
          {/if}
          {#if opening === id(p)}
            <p class="text-2xs text-muted" role="status" data-testid="prompt-opening">{i18n.t("prompts.opening")}</p>
          {/if}
          {#if editing === id(p)}
            <textarea {...plainText}
              class="field min-h-[12rem] font-mono text-xs"
              dir="ltr"
              aria-label={i18n.t("prompts.editorLabel", { name: `${roleName(p.role)} · ${p.action}` })}
              bind:value={draft}
              disabled={busy}
              data-testid="prompt-editor"
            ></textarea>
            <div class="flex items-center justify-end gap-2">
              <button type="button" class="btn btn-sm" disabled={busy} onclick={cancelEdit}>{i18n.t("prompts.cancel")}</button>
              <button type="button" class="btn btn-sm btn-primary" disabled={busy || !draft.trim() || draft === original} onclick={() => void apply(p, "config_prompt_set")} data-testid="prompt-save">{i18n.t("prompts.save")}</button>
            </div>
          {/if}
        </li>
      {/each}
    </ul>
    {#if seq !== null}
      <p class="px-1 text-2xs text-faint">{i18n.t("prompts.pinned", { version: seq })}</p>
    {/if}
  {/if}
  {#if status}<p class="px-1 text-xs text-muted" role="status">{status}</p>{/if}
  {#if error}<p class="px-1 text-xs text-danger" role="alert">{error}</p>{/if}
  {#if loadFailed}
    <div class="px-1">
      <button type="button" class="btn btn-sm" disabled={loading} onclick={() => void load(repoPath)} data-testid="prompts-retry">{i18n.t("prompts.retry")}</button>
    </div>
  {/if}
</div>
