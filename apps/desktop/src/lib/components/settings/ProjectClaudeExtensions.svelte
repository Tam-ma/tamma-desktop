<!--
  Repository Claude MCP servers and plugins for one project: exact pinned definition (command,
  args, env, URL, headers, source, and local files) and per-entry computer-only approval controls.
  On the project page it lets the person approve or turn off each exact entry; as a `notice`
  (in chat) it summarizes unapproved entries and leads to the project page.
-->
<script lang="ts">
  import { untrack } from "svelte";
  import { isolate } from "../../i18n/bidi";
  import { i18n } from "../../i18n/i18n.svelte";
  import type { MessageKey } from "../../i18n/catalog.en";
  import { visible } from "../../settings/git-programs.svelte";
  import { projectClaude, type ProjectClaudeEntry } from "../../settings/project-claude.svelte";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";

  let { projectId, notice = false }: { projectId: string; notice?: boolean } = $props();

  const standing = $derived(projectClaude.standings[projectId]);
  const error = $derived(projectClaude.errors[projectId]);
  const open = $derived(standing?.entries.some((e) => e.state === "asked") === true);
  const visibleEntries = $derived(
    standing ? (notice ? standing.entries.filter((e) => e.state === "asked") : standing.entries) : [],
  );
  const shown = $derived(
    standing && (notice ? projectClaude.waits(projectId) && visibleEntries.length > 0 : standing.entries.length > 0),
  );
  const sep = $derived(i18n.locale === "ar" ? "، " : ", ");
  const names = (list: string[]) => list.map((name) => isolate(visible(name))).join(sep);

  let busyId = $state<string | null>(null);

  $effect(() => {
    if (daemon.connection.phase !== "connected") return;
    const id = projectId;
    untrack(() => void projectClaude.load(id));
  });

  async function decide(entry: ProjectClaudeEntry, allow: boolean) {
    busyId = entry.id;
    try {
      await projectClaude.answer(projectId, entry.id, entry.digest, allow);
    } finally {
      if (busyId === entry.id) busyId = null;
    }
  }

  function commandLine(entry: ProjectClaudeEntry): string {
    const parts = [entry.command ?? "", ...entry.args].filter(Boolean);
    return parts.map(visible).join(" ");
  }

  function reasonKey(entry: ProjectClaudeEntry): MessageKey {
    switch (entry.unanswerableReason) {
      case "reserved_name":
        return "projectClaude.reason.reservedName";
      case "symlink":
        return "projectClaude.reason.symlink";
      case "too_many_files":
        return "projectClaude.reason.tooManyFiles";
      case "invalid_definition":
        return "projectClaude.reason.invalidDefinition";
      default:
        return "projectClaude.reason.unreadable";
    }
  }
</script>

{#if shown && standing}
  <div
    class="my-1.5 flex basis-full flex-col gap-1.5 rounded-control border px-3 py-2 text-xs {open ? 'border-warn/60' : 'border-line'}"
    role="group"
    aria-label={i18n.t("projectClaude.title")}
    data-testid={notice ? "project-claude-notice" : `project-claude-${projectId}`}
    data-state={standing.state}
  >
    <p class="font-medium">{i18n.t("projectClaude.title")}</p>
    {#if open}<p class="text-muted">{i18n.t("projectClaude.intro")}</p>{/if}
    <ul class="flex flex-col gap-2" data-testid="project-claude-list">
      {#each visibleEntries as entry (entry.id)}
        {@const envEntries = Object.entries(entry.env)}
        {@const headerKeys = Object.keys(entry.headers)}
        <li
          class="flex flex-col gap-1 rounded border border-line/70 px-2.5 py-2"
          data-testid="project-claude-entry-{entry.name}"
          data-entry-state={entry.state}
        >
          <div class="flex flex-wrap items-center gap-1.5">
            <span class="chip !h-5 text-2xs">{i18n.t(entry.kind === "mcp_server" ? "projectClaude.kind.mcpServer" : "projectClaude.kind.plugin")}</span>
            <span class="font-medium break-all" dir="auto">{isolate(visible(entry.name))}</span>
            <span class="font-mono text-2xs text-faint" dir="ltr">#{entry.digest.slice(0, 12)}</span>
          </div>
          {#if entry.changed}
            <p class="font-medium text-warn" dir="auto" data-testid="project-claude-changed">
              {i18n.t("projectClaude.changed", { fields: names(entry.changedFields) })}
            </p>
          {/if}
          {#if entry.kind === "mcp_server"}
            {#if entry.command}
              <p class="font-mono text-2xs break-all whitespace-pre-wrap" dir="ltr">{commandLine(entry)}</p>
            {:else if entry.url}
              <p class="font-mono text-2xs break-all whitespace-pre-wrap" dir="ltr">{visible(entry.transport ?? "http")} {visible(entry.url)}</p>
            {/if}
            {#if entry.cwd}
              <p class="font-mono text-2xs break-all text-faint" dir="ltr">cwd: {visible(entry.cwd)}</p>
            {/if}
            {#if envEntries.length}
              <p class="font-mono text-2xs break-all text-faint" dir="ltr">
                env: {envEntries.map(([k, v]) => `${visible(k)}=${visible(v)}`).join(", ")}
              </p>
            {/if}
            {#if headerKeys.length}
              <p class="font-mono text-2xs break-all text-faint" dir="ltr">
                headers: {headerKeys.map(visible).join(", ")}
              </p>
            {/if}
          {:else if entry.source}
            <p class="font-mono text-2xs break-all whitespace-pre-wrap" dir="ltr">{visible(entry.source)}</p>
          {/if}
          {#if entry.namedIn}
            <p class="break-all text-faint" dir="auto">{i18n.t("projectClaude.namedIn", { file: isolate(visible(entry.namedIn)) })}</p>
          {/if}
          {#if entry.files.length}
            <p class="break-all text-faint" dir="auto" data-testid="project-claude-files">
              {i18n.t("projectClaude.files", { files: names(entry.files) })}
            </p>
          {/if}
          {#if !entry.answerable}
            <p class="break-all text-warn" dir="auto" data-testid="project-claude-cannot-allow">{i18n.t(reasonKey(entry))}</p>
          {/if}
          {#if entry.state === "approved"}
            <p class="text-muted">{i18n.t("projectClaude.state.approved")}</p>
          {:else if entry.state === "off"}
            <p class="text-muted">{i18n.t("projectClaude.state.off")}</p>
          {/if}
          {#if !notice}
            <div class="flex flex-wrap items-center gap-2 pt-0.5">
              {#if entry.state === "approved"}
                <button
                  type="button"
                  class="btn btn-sm"
                  disabled={busyId !== null || !daemon.isLive}
                  onclick={() => void decide(entry, false)}
                  data-testid="project-claude-revoke-{entry.name}"
                >{i18n.t("projectClaude.turnOff")}</button>
              {:else}
                {#if entry.answerable}
                  <button
                    type="button"
                    class="btn btn-sm"
                    disabled={busyId !== null || !daemon.isLive}
                    onclick={() => void decide(entry, true)}
                    data-testid="project-claude-allow-{entry.name}"
                  >{i18n.t("projectClaude.allow")}</button>
                {/if}
                {#if entry.state === "asked"}
                  <button
                    type="button"
                    class="btn btn-sm"
                    disabled={busyId !== null || !daemon.isLive}
                    onclick={() => void decide(entry, false)}
                    data-testid="project-claude-off-{entry.name}"
                  >{i18n.t("projectClaude.keepOff")}</button>
                {/if}
              {/if}
            </div>
          {/if}
        </li>
      {/each}
    </ul>
    {#if notice}
      <div class="flex flex-wrap items-center gap-2">
        <button
          type="button"
          class="btn btn-sm"
          onclick={() => ui.showSettings("projects", "projects")}
          data-testid="project-claude-open"
        >{i18n.t("projectClaude.openProject")}</button>
        <span class="text-muted">{i18n.t("projectClaude.nextTurn")}</span>
      </div>
    {/if}
  </div>
{/if}
{#if error && !notice}
  <p role="alert" class="basis-full text-xs text-danger" data-testid="project-claude-error">
    {i18n.t("projectClaude.loadFailed", { reason: error })}
  </p>
{/if}
