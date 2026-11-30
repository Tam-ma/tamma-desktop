<!--
  External `tamma://new` links never auto-execute (D5-1 AC8): the user
  confirms, and the prompt is only staged into the composer draft.
-->
<script lang="ts">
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
    <AlertDialog.Overlay class="fixed inset-0 z-40 bg-black/50" />
    <AlertDialog.Content class="fixed top-1/3 left-1/2 z-50 w-[460px] max-w-[90vw] -translate-x-1/2 rounded-lg border border-border bg-surface p-5 shadow-2xl">
      <AlertDialog.Title class="text-base font-semibold">Open link from {pending?.source ?? "an external app"}?</AlertDialog.Title>
      <AlertDialog.Description class="mt-2 text-sm text-muted">
        This link wants to start a new workflow. Nothing runs until you review and send it from the composer.
      </AlertDialog.Description>
      {#if pending?.prompt}
        <pre class="mt-3 max-h-40 overflow-auto rounded bg-bg p-2 text-xs whitespace-pre-wrap">{pending.prompt}</pre>
      {/if}
      <div class="mt-5 flex justify-end gap-2">
        <AlertDialog.Cancel class="rounded-md border border-border px-3 py-1.5 text-sm">Ignore</AlertDialog.Cancel>
        <AlertDialog.Action class="rounded-md bg-accent px-3 py-1.5 text-sm font-semibold text-on-accent" onclick={stage}>Stage in composer</AlertDialog.Action>
      </div>
    </AlertDialog.Content>
  </AlertDialog.Portal>
</AlertDialog.Root>
