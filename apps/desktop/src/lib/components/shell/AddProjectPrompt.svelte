<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import { addProjectFromPath, addProjectFromWindow } from "../../shell/add-project";

  const uid = $props.id();
  let path = $state("");
  let error = $state("");
  let busy = $state(false);

  // A typed or pasted path goes through the same checks as the dialog's folder.
  async function addTyped(event: SubmitEvent) {
    event.preventDefault();
    if (busy) return;
    busy = true;
    error = "";
    try {
      const notice = await addProjectFromPath(path);
      if (notice?.level === "error") {
        error = notice.message;
        return;
      }
      path = "";
      if (notice) ui.notice = notice;
    } finally {
      busy = false;
    }
  }
</script>

<div class="flex flex-col items-center gap-2 py-3">
  <button class="btn btn-primary" disabled={!daemon.isLive} onclick={() => void addProjectFromWindow()} data-testid="add-project-prompt">{i18n.t("project.folder")}</button>
  <p class="text-xs text-muted">{i18n.t("project.drop")}</p>
  <form class="flex w-full max-w-sm flex-col gap-1" onsubmit={addTyped} data-testid="add-project-path-form">
    <label class="text-xs text-muted" for="{uid}-path">{i18n.t("project.path.label")}</label>
    <div class="flex gap-1.5">
      <input id="{uid}-path" class="field !h-8 min-w-0 flex-1 font-mono text-xs" type="text" dir="ltr" autocomplete="off" spellcheck="false"
        placeholder={i18n.t("project.path.placeholder")}
        aria-invalid={error ? "true" : undefined} aria-describedby={error ? `${uid}-error` : undefined}
        bind:value={path} oninput={() => (error = "")} disabled={!daemon.isLive} data-testid="add-project-path" />
      <button type="submit" class="btn !h-8" disabled={!daemon.isLive || busy || !path.trim()} data-testid="add-project-path-submit">{i18n.t("project.path.add")}</button>
    </div>
    {#if error}<p id="{uid}-error" class="text-xs text-danger" role="alert" data-testid="add-project-path-error">{error}</p>{/if}
  </form>
</div>
