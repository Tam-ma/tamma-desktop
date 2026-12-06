<!--
  Settings › Projects: this computer's projects folder, where New project and Clone make folders.
  It lives in Tamma Desktop's own settings; the native host checks it (absolute, not hidden,
  not in Tamma's data folder).
-->
<script lang="ts">
  import { plainText } from "../../text-entry";
  import { i18n } from "../../i18n/i18n.svelte";
  import type { ProjectsRoot } from "../../ipc/types";
  import { thisComputer } from "../../shell/add-project-target.svelte";
  import { addProjectError } from "../../shell/new-project.svelte";

  const uid = $props.id();
  let root = $state<ProjectsRoot | null>(null);
  let typed = $state("");
  let error = $state("");
  let busy = $state(false);
  let rootVersion = 0;

  $effect(() => {
    let active = true;
    const version = rootVersion;
    // A failed read leaves the path blank; choosing or saving one shows its own error.
    thisComputer.projectsRoot().then(
      (r) => {
        if (active && version === rootVersion) root = r;
      },
      () => {
        if (active && version === rootVersion) root = null;
      },
    );
    return () => {
      active = false;
    };
  });

  async function run(change: () => Promise<ProjectsRoot | null>) {
    if (busy) return;
    busy = true;
    error = "";
    try {
      const next = await change();
      if (next) {
        rootVersion += 1;
        root = next;
        typed = "";
      }
    } catch (e) {
      error = addProjectError(e);
    } finally {
      busy = false;
    }
  }
</script>

<div class="card flex flex-col gap-2 p-3" data-testid="projects-root">
  <div class="flex items-baseline justify-between gap-2">
    <h3 class="text-[13px] font-semibold">{i18n.t("project.root.title")}</h3>
    {#if root?.isDefault}<span class="chip !h-5 text-2xs" data-testid="projects-root-default">{i18n.t("project.root.default")}</span>{/if}
  </div>
  <p class="text-xs text-muted">{i18n.t("project.root.summary")}</p>
  <p class="truncate font-mono text-xs" dir="ltr" data-testid="projects-root-path">{root?.path ?? "—"}</p>
  <div class="flex flex-wrap gap-1.5">
    <button type="button" class="btn btn-sm" disabled={busy} onclick={() => void run(() => thisComputer.pickProjectsRoot())} data-testid="projects-root-pick">{i18n.t("project.root.pick")}</button>
    {#if root && !root.isDefault}
      <button type="button" class="btn btn-sm" disabled={busy} onclick={() => void run(() => thisComputer.setProjectsRoot(null))} data-testid="projects-root-reset">{i18n.t("project.root.reset")}</button>
    {/if}
  </div>
  <form class="flex flex-col gap-1" onsubmit={(e) => { e.preventDefault(); if (typed.trim()) void run(() => thisComputer.setProjectsRoot(typed)); }}>
    <label class="text-xs text-muted" for="{uid}-root">{i18n.t("project.root.input")}</label>
    <div class="flex gap-1.5">
      <input {...plainText} id="{uid}-root" class="field !h-8 min-w-0 flex-1 font-mono text-xs" type="text" dir="ltr" autocomplete="off"
        placeholder="~/Projects" aria-invalid={error ? "true" : undefined} aria-describedby={error ? `${uid}-error` : undefined}
        bind:value={typed} oninput={() => (error = "")} disabled={busy} data-testid="projects-root-input" />
      <button type="submit" class="btn !h-8" disabled={busy || !typed.trim()} data-testid="projects-root-save">{i18n.t("project.root.save")}</button>
    </div>
  </form>
  {#if error}<p id="{uid}-error" class="text-xs text-danger" role="alert" data-testid="projects-root-error">{error}</p>{/if}
</div>
