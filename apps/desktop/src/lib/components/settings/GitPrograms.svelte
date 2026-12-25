<!--
  The programs a project's own Git settings name: which, when each would run, where it is named,
  and the person's answer. On the project page it asks; as a `notice` (chat, a stopped run) it
  says the same and leads there. Settings and file names come from the local-only
  `project_git_programs_get` op and are shown only on this computer.
-->
<script lang="ts">
  import { untrack } from "svelte";
  import { isolate } from "../../i18n/bidi";
  import { i18n } from "../../i18n/i18n.svelte";
  import { gitPrograms, knownTool, visible } from "../../settings/git-programs.svelte";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";

  let { projectId, notice = false }: { projectId: string; notice?: boolean } = $props();

  const standing = $derived(gitPrograms.standings[projectId]);
  const error = $derived(gitPrograms.errors[projectId]);
  const open = $derived(standing?.state === "asked" || standing?.state === "stopped");
  const shown = $derived(standing && (notice ? gitPrograms.waits(projectId) : standing.state !== "none"));
  const names = (list: string[]) => list.map((name) => isolate(visible(name))).join(i18n.locale === "ar" ? "، " : ", ");
  // What Tamma can't read, by name, and what to do. A missing Git LFS says so at its setting.
  const cannotUse = $derived.by(() => {
    if (!standing) return [];
    const settings = [...new Set(standing.programs.filter((p) => p.when === "unknown").map((p) => p.setting))];
    const reasons = [];
    if (settings.length) reasons.push(i18n.t("gitPrograms.unreadSetting", { names: names(settings) }));
    if (standing.unread.length) reasons.push(i18n.t("gitPrograms.unreadFile", { names: names(standing.unread) }));
    if (!reasons.length && !standing.programs.some((p) => p.missing)) reasons.push(i18n.t("gitPrograms.cannotUse"));
    return reasons;
  });
  let busy = $state(false);

  $effect(() => {
    if (daemon.connection.phase !== "connected") return;
    const id = projectId;
    untrack(() => void gitPrograms.load(id));
  });

  async function answer(use: boolean) {
    busy = true;
    try { await gitPrograms.answer(projectId, use); } finally { busy = false; }
  }
</script>

{#if shown && standing}
  <div class="my-1.5 flex basis-full flex-col gap-1.5 rounded-control border px-3 py-2 text-xs {open ? 'border-warn/60' : 'border-line'}"
    role="group" aria-label={i18n.t("gitPrograms.title")} data-testid={notice ? "git-programs-notice" : `git-programs-${projectId}`} data-state={standing.state}>
    <p class="font-medium">{i18n.t("gitPrograms.title")}</p>
    {#if open}<p class="text-muted">{i18n.t("gitPrograms.intro")}</p>{/if}
    {#if standing.changed.length}<p class="font-medium text-warn" dir="auto" data-testid="git-programs-changed">{i18n.t("gitPrograms.changed", { names: names(standing.changed) })}</p>{/if}
    <ul class="flex flex-col gap-1.5" data-testid="git-programs-list">
      {#each standing.programs as program (`${program.setting}\0${program.value}`)}
        {@const tool = knownTool(program)}
        <li>
          {#if tool}<p class="font-medium">{i18n.t(`gitPrograms.tool.${tool}`)}</p>{/if}
          <p class="font-mono text-2xs break-all whitespace-pre-wrap" dir="ltr">{visible(program.setting)} = {visible(program.value)}</p>
          <p class="text-muted">{i18n.t(`gitPrograms.when.${program.when}`)}</p>
        </li>
      {/each}
    </ul>
    {#if standing.namedIn.length}<p class="break-all text-faint" dir="auto">{i18n.t("gitPrograms.namedIn", { files: names(standing.namedIn) })}</p>{/if}
    {#if standing.files.length}<p class="break-all text-faint" dir="auto" data-testid="git-programs-files">{i18n.t("gitPrograms.files", { files: names(standing.files) })}</p>{/if}
    {#if open}
      {#each standing.elsewhere as other (other.file)}
        <p class="break-all text-warn" dir="auto" data-testid="git-programs-elsewhere">{i18n.t("gitPrograms.elsewhere", { file: names([other.file]), versions: names(other.versions) })}</p>
      {/each}
    {/if}
    {#if open && standing.programs.some((p) => p.when === "files")}<p class="text-muted">{i18n.t("gitPrograms.filterHint")}</p>{/if}
    {#if open && !standing.answerable}
      {#each cannotUse as reason (reason)}
        <p class="break-all text-warn" dir="auto" data-testid="git-programs-cannot-use">{reason}</p>
      {/each}
    {/if}
    {#if standing.state === "used"}<p class="text-muted">{i18n.t("gitPrograms.state.used")}</p>
    {:else if standing.state === "stopped"}<p class="text-muted">{i18n.t("gitPrograms.state.stopped")}</p>{/if}
    <div class="flex flex-wrap items-center gap-2">
      {#if notice}
        <button type="button" class="btn btn-sm" onclick={() => ui.showSettings("projects", "projects")} data-testid="git-programs-open">{i18n.t("gitPrograms.openProject")}</button>
        <span class="text-muted">{i18n.t("gitPrograms.startAgain")}</span>
      {:else if standing.state === "used"}
        <button type="button" class="btn btn-sm" disabled={busy || !daemon.isLive} onclick={() => void answer(false)} data-testid="git-programs-stop">{i18n.t("gitPrograms.withdraw")}</button>
      {:else}
        {#if standing.answerable}<button type="button" class="btn btn-sm" disabled={busy || !daemon.isLive} onclick={() => void answer(true)} data-testid="git-programs-use">{i18n.t("gitPrograms.use")}</button>{/if}
        {#if standing.state === "asked"}<button type="button" class="btn btn-sm" disabled={busy || !daemon.isLive} onclick={() => void answer(false)} data-testid="git-programs-stop">{i18n.t("gitPrograms.stop")}</button>{/if}
        {#if standing.waiting}<span class="text-muted">{i18n.t("gitPrograms.startAgain")}</span>{/if}
      {/if}
    </div>
  </div>
{/if}
{#if error && !notice}<p role="alert" class="basis-full text-xs text-danger" data-testid="git-programs-error">{i18n.t("gitPrograms.loadFailed", { reason: error })}</p>{/if}
