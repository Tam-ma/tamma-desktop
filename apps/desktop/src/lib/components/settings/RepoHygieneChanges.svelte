<!--
  Show changes for a repository check: the .gitignore lines and the files git would stop
  tracking. File names come from the local-only `repo_hygiene_proposal` op and are shown
  only here, on this computer.
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import { arr, b, obj, s } from "../../ipc/daemon-ops";
  import { daemon } from "../../stores/daemon.svelte";

  let { workflowId }: { workflowId: string } = $props();

  let rules = $state<string[]>([]);
  let untrack = $state<string[]>([]);
  let warning = $state(false);
  let loaded = $state(false);
  let error = $state("");

  function apply(raw: unknown, forId: string) {
    // An answer for an earlier run (the view moved on) is dropped.
    if (forId !== workflowId) return;
    const p = obj(raw);
    rules = arr(p["gitignore_added"]).map((v) => s(v)).filter(Boolean);
    untrack = arr(p["untrack"]).map((v) => s(v)).filter(Boolean);
    warning = b(p["secret_warning"]);
    loaded = true;
  }

  $effect(() => {
    const id = workflowId;
    rules = [];
    untrack = [];
    warning = false;
    loaded = false;
    error = "";
    void daemon.call({ op: "repo_hygiene_proposal", workflow_id: id }).then(
      (raw) => apply(raw, id),
      (e: unknown) => {
        if (id === workflowId) error = e instanceof Error ? e.message : String(e);
      },
    );
  });

  async function keep(path: string) {
    error = "";
    try {
      const id = workflowId;
      apply(await daemon.call({ op: "repo_hygiene_keep", workflow_id: id, path }), id);
    } catch (e) { error = e instanceof Error ? e.message : String(e); }
  }
</script>

<div class="mt-2 flex flex-col gap-2 rounded-lg border border-line bg-surface-2 px-3 py-2 text-xs" data-testid="repo-hygiene-changes">
  {#if error}<p role="alert" class="text-danger">{error}</p>{/if}
  {#if !loaded}<p class="text-muted">{i18n.t("hygiene.loading")}</p>
  {:else if !rules.length && !untrack.length}<p class="text-muted">{i18n.t("hygiene.noChanges")}</p>
  {:else}
    {#if warning}<p class="text-danger">{i18n.t("hygiene.secretTrackedWarning")}</p>{/if}
    {#if rules.length}
      <p class="font-medium">{i18n.t("hygiene.gitignoreAdded")}</p>
      <pre class="overflow-x-auto font-mono text-2xs" data-testid="repo-hygiene-rules">{rules.map((r) => `+ ${r}`).join("\n")}</pre>
    {/if}
    {#if untrack.length}
      <p class="font-medium">{i18n.t("hygiene.untrackList")}</p>
      <ul class="flex flex-col gap-1" data-testid="repo-hygiene-untrack">
        {#each untrack as path, i (path)}
          <li class="flex items-center gap-2">
            <span class="min-w-0 flex-1 truncate font-mono text-2xs" dir="ltr">{path}</span>
            <button data-testid="repo-hygiene-keep-{i}" type="button" class="text-xs" onclick={() => void keep(path)}>{i18n.t("hygiene.keep")}</button>
          </li>
        {/each}
      </ul>
    {/if}
  {/if}
</div>
