<script lang="ts">
  import { untrack } from "svelte";
  import { i18n } from "../../i18n/i18n.svelte";
  import { plainText } from "../../text-entry";
  import type { OrcItem } from "../../ipc/types";
  import { startProposals } from "../../stores/startProposals.svelte";

  /** A start waiting for "Approve and start": the same card, and state, wherever it shows. */
  let { item, proposalId }: { item: Extract<OrcItem, { kind: "activity" }>; proposalId: string } = $props();

  const view = $derived(startProposals.view(item.projectId, proposalId));
  const waiting = $derived(startProposals.waiting(item.projectId, proposalId));
  const shownDetails = $derived(view?.details ?? item.details);
  // The commands as the person edits them on the card (null: as shown). Approving confirms
  // them for the project, so the checks card does not ask again.
  let testEdit = $state<string | null>(null);
  let lintEdit = $state<string | null>(null);
  const testValue = $derived(testEdit ?? view?.test ?? "");
  const lintValue = $derived(lintEdit ?? view?.lint ?? "");
  const testMissing = $derived(Boolean(view?.test) && !testValue.trim());
  function approve(): void {
    void startProposals.approve(item.projectId, proposalId, {
      ...(testEdit !== null ? { test: testEdit } : {}),
      ...(lintEdit !== null ? { lint: lintEdit } : {}),
    });
  }
  $effect(() => {
    const projectId = item.projectId;
    const id = proposalId;
    untrack(() => startProposals.load(projectId, id));
  });
</script>

<div class="rounded-lg border border-warn/50 bg-surface-2 px-3 py-2 text-xs text-fg" data-testid="orc-start-proposal" data-project-id={item.projectId}>
  {item.label}
  {#if shownDetails.length}<p class="whitespace-pre-wrap" data-testid="orc-proposal-details">{shownDetails.join("\n")}</p>{/if}
  {#if view?.test || view?.lint}
    {#if waiting || view.busy}
      <div class="mt-1 flex flex-col gap-1" data-testid="orc-start-checks">
        {#if view.test}
          <label class="flex flex-col gap-1 text-2xs text-muted">
            <span class="text-xs text-fg">{i18n.t("chat.start.testCommand")}</span>
            <input {...plainText} type="text" class="field w-full font-mono text-xs" autocomplete="off" dir="ltr"
              value={testValue} oninput={(e) => (testEdit = e.currentTarget.value)} disabled={!waiting}
              data-testid="orc-start-test-input" />
            <!-- Approving lets this command run without asking: the person sees all of it. -->
            <span class="whitespace-pre-wrap break-all font-mono text-2xs text-fg" dir="ltr" data-testid="orc-start-test-full">{testValue}</span>
          </label>
        {/if}
        {#if view.lint}
          <label class="flex flex-col gap-1 text-2xs text-muted">
            <span class="text-xs text-fg">{i18n.t("chat.start.lintCommand")}</span>
            <input {...plainText} type="text" class="field w-full font-mono text-xs" autocomplete="off" dir="ltr"
              value={lintValue} oninput={(e) => (lintEdit = e.currentTarget.value)} disabled={!waiting}
              data-testid="orc-start-lint-input" />
            <!-- Approving lets this command run without asking: the person sees all of it. -->
            <span class="whitespace-pre-wrap break-all font-mono text-2xs text-fg" dir="ltr" data-testid="orc-start-lint-full">{lintValue}</span>
          </label>
        {/if}
        <p class="text-2xs text-faint">{i18n.t("chat.start.checksConfirm")}</p>
      </div>
    {:else}
      <p class="whitespace-pre-wrap" data-testid="orc-start-checks-shown">{[
        view.test ? i18n.t("chat.start.testShown", { command: view.test }) : null,
        view.lint ? i18n.t("chat.start.lintShown", { command: view.lint }) : null,
      ].filter(Boolean).join("\n")}</p>
    {/if}
  {/if}
  {#if view?.status === "loading"}<p class="text-2xs text-faint" data-testid="orc-proposal-loading">{i18n.t("chat.start.loading")}</p>{/if}
  {#if view?.status === "error"}
    <div class="mt-1 flex items-center gap-2" role="alert" data-testid="orc-proposal-error">
      <span class="text-danger">{view.loadError}</span>
      <button type="button" class="btn btn-sm" onclick={() => startProposals.load(item.projectId, proposalId)} data-testid="orc-proposal-retry">{i18n.t("chat.start.retry")}</button>
    </div>
  {/if}
  <div class="mt-1 flex flex-wrap items-center gap-2">
    <button class="btn btn-sm" disabled={!waiting || testMissing} onclick={approve} data-testid="orc-row-action">{i18n.t("chat.start.approve")}</button>
    <button class="btn btn-sm" disabled={!waiting} onclick={() => startProposals.dismiss(item.projectId, proposalId)} data-testid="orc-start-dismiss">{i18n.t("chat.start.dismiss")}</button>
  </div>
  {#if view?.actionError}<p class="mt-1 whitespace-pre-wrap text-danger" role="alert" data-testid="orc-start-action-error">{view.actionError}</p>{/if}
</div>
