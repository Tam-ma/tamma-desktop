<!--
  Readable inline preview for workflow documents attached to a human gate
  (e.g. "Accept Plan r1"). Renders summary, planned steps, files, and checks
  directly without requiring an external Reading Room HTML page.
-->
<script lang="ts">
  import CollapsibleSummary from "./CollapsibleSummary.svelte";
  import { i18n } from "../../i18n/i18n.svelte";
  import type { LawhDecision } from "../../ipc/types";
  import { extractDocumentView } from "../../lawh/document-view";
  import { daemon } from "../../stores/daemon.svelte";

  let {
    decision,
    maxHeight = "16rem",
    projectName = null,
    hideVerdict = false,
  }: { decision: LawhDecision; maxHeight?: string; hideVerdict?: boolean; projectName?: string | null } = $props();

  let loading = $state(false);
  let attemptedId = $state<string | null>(null);

  $effect(() => {
    const id = decision.id;
    const docId = decision.documentId;
    if (decision.documentBody || !docId || attemptedId === docId || daemon.connection.phase !== "connected") return;
    attemptedId = docId;
    loading = true;
    void daemon
      .loadDecisionDocument(id)
      .catch(() => null)
      .finally(() => {
        loading = false;
      });
  });

  const view = $derived(extractDocumentView(decision.documentBody, { projectName, stepTitles: decision.stepTitles }));
</script>

{#if loading && !view}
  <p class="mt-2 rounded-lg border border-line bg-surface-2 px-3 py-2 text-2xs text-muted" data-testid="decision-doc-loading">
    {i18n.t("decision.planLoading")}
  </p>
{:else if view}
  <div
    class="mt-2 flex flex-col gap-2.5 overflow-y-auto rounded-lg border border-line bg-surface-2 p-3 text-xs"
    style:max-height={maxHeight}
    data-testid="decision-document"
  >
    {#if view.summary}
      <div>
        <p class="text-2xs font-medium text-faint">{i18n.t("decision.planSummary")}</p>
        <CollapsibleSummary text={view.summary} class="mt-0.5 leading-relaxed whitespace-pre-wrap text-fg" />
      </div>
    {/if}
    {#if view.bodyText}
      <p class="leading-relaxed whitespace-pre-wrap text-fg">{view.bodyText}</p>
    {/if}
    {#if view.tasks.length > 0}
      <div>
        <p class="text-2xs font-medium text-faint">{i18n.t("decision.planTasks")}</p>
        <ol class="mt-1.5 flex flex-col gap-2">
          {#each view.tasks as task, idx (task.id || idx)}
            <li class="rounded-md border border-line bg-surface px-2.5 py-2">
              <p class="font-medium text-fg">
                <span class="me-1.5 text-2xs text-muted tabular-nums">{idx + 1}.</span>{task.title}
              </p>
              {#if task.files.length > 0}
                <p class="mt-1 text-2xs text-muted">
                  <span class="font-medium text-faint">{i18n.t("decision.planFiles")}:</span>
                  <span class="ms-1 font-mono break-all">{task.files.join(", ")}</span>
                </p>
              {/if}
              {#if task.testIntent}
                <p class="mt-0.5 text-2xs text-muted">
                  <span class="font-medium text-faint">{i18n.t("decision.planTestIntent")}:</span>
                  <span class="ms-1">{task.testIntent}</span>
                </p>
              {/if}
              {#if task.dependsOn.length > 0}
                <p class="mt-0.5 text-2xs text-muted">
                  {i18n.t("decision.planDependsOnList", { steps: task.dependsOn.map((step) => `'${step}'`).join(", ") })}
                </p>
              {/if}
            </li>
          {/each}
        </ol>
      </div>
    {/if}
    {#each view.sections.filter(section => !hideVerdict || section.heading !== "Verdict") as sec (sec.heading)}
      <div>
        <p class="text-2xs font-medium text-faint">{sec.heading}</p>
        <ul class="mt-1 flex list-disc flex-col gap-1 ps-4 text-muted">
          {#each sec.items as item, idx (`${sec.heading}-${idx}`)}
            <li class="whitespace-pre-wrap break-words">{item}</li>
          {/each}
        </ul>
      </div>
    {/each}
  </div>
{/if}
