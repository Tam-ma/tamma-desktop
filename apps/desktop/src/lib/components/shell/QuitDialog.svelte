<script lang="ts">
  import { AlertDialog } from "bits-ui";
  import { i18n } from "../../i18n/i18n.svelte";
  import { requestQuit } from "../../shell/quit";
  import { ui } from "../../stores/ui.svelte";
  import { updates } from "../../stores/updates.svelte";
  const updating = $derived(ui.quitCount === null && updates.phase === "confirm");
  const count = $derived(updating ? updates.working : ui.quitCount ?? 0);
  /** Quit or Keep running: the dialog closes here, so it never also sends a cancel. */
  function choose(choice: "quit" | "background") {
    ui.quitCount = null;
    void requestQuit(choice);
  }
  function dismiss() {
    if (updating) updates.phase = "ready";
    else {
      ui.quitCount = null;
      // The host holds automatic restarts while the prompt is open; closing it lets them resume.
      void requestQuit("cancel");
    }
  }
</script>

<AlertDialog.Root open={ui.quitCount !== null || updating} onOpenChange={(open) => { if (!open) dismiss(); }}>
  <AlertDialog.Portal>
    <AlertDialog.Overlay class="fixed inset-0 z-40 bg-scrim" />
    <AlertDialog.Content class="dialog-surface fixed top-1/3 left-1/2 z-50 w-[480px] max-w-[90vw] -translate-x-1/2 p-6 text-fg">
      <AlertDialog.Title class="text-base font-semibold">{i18n.t(updating ? "updates.restart" : "app.quit")}</AlertDialog.Title>
      <AlertDialog.Description class="mt-3 text-sm leading-relaxed text-muted">
        {i18n.t(count < 0 ? "app.unknown" : count === 1 ? "app.one" : "app.many", { count })}
        {#if updating}{i18n.t("updates.ask")}{/if}
      </AlertDialog.Description>
      <div class="mt-6 flex flex-wrap justify-end gap-2">
        <AlertDialog.Cancel class="btn">{i18n.t(updating ? "updates.later" : "common.cancel")}</AlertDialog.Cancel>
        {#if !updating}<AlertDialog.Action class="btn" onclick={() => choose("background")}>{i18n.t("app.background")}</AlertDialog.Action>{/if}
        <AlertDialog.Action class="btn btn-danger" onclick={() => updating ? void updates.install() : choose("quit")}>{i18n.t(updating ? "updates.update" : "app.confirm")}</AlertDialog.Action>
      </div>
    </AlertDialog.Content>
  </AlertDialog.Portal>
</AlertDialog.Root>
