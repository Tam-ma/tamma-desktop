<!--
  External `tamma://new` links never auto-execute (D5-1 AC8): the user
  confirms, and the prompt is only staged into the composer draft.
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import { AlertDialog } from "bits-ui";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";

  const pending = $derived(ui.pendingNewWorkflow);

  function stage(): void {
    const p = pending;
    const pid = daemon.state.activeProjectId;
    if (p && pid) ui.setDraft(pid, p.prompt);
    ui.pendingNewWorkflow = null;
  }
</script>

<AlertDialog.Root open={pending !== null} onOpenChange={(o) => !o && (ui.pendingNewWorkflow = null)}>
  <AlertDialog.Portal>
    <AlertDialog.Overlay class="fixed inset-0 z-40 bg-scrim" />
    <AlertDialog.Content class="dialog-surface fixed top-1/3 left-1/2 z-50 w-[460px] max-w-[90vw] -translate-x-1/2 p-6">
      <AlertDialog.Title class="text-base font-semibold">{pending?.source ? i18n.t("link.title", { source: pending.source }) : i18n.t("link.titleUnknown")}</AlertDialog.Title>
      <AlertDialog.Description class="mt-3 text-sm leading-relaxed text-muted">
        {i18n.t("link.body")}
      </AlertDialog.Description>
      {#if pending?.prompt}
        <pre class="mt-3 max-h-40 overflow-auto rounded-control border border-line bg-bg p-3 text-xs whitespace-pre-wrap" dir="auto">{pending.prompt}</pre>
      {/if}
      <div class="mt-6 flex justify-end gap-2">
        <AlertDialog.Cancel class="btn">{i18n.t("link.ignore")}</AlertDialog.Cancel>
        <AlertDialog.Action class="btn btn-primary" onclick={stage}>{i18n.t("link.stage")}</AlertDialog.Action>
      </div>
    </AlertDialog.Content>
  </AlertDialog.Portal>
</AlertDialog.Root>
