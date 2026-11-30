<script lang="ts">
  import { AlertDialog } from "bits-ui";
  import { i18n } from "../../i18n/i18n.svelte";
  import { requestQuit } from "../../shell/quit";
  import { ui } from "../../stores/ui.svelte";
  import { updates } from "../../stores/updates.svelte";
  const updating = $derived(ui.quitCount === null && updates.phase === "confirm");
  const count = $derived(updating ? updates.working : ui.quitCount ?? 0);
  function dismiss() {
    if (updating) updates.phase = "ready";
    else ui.quitCount = null;
  }
</script>

<AlertDialog.Root open={ui.quitCount !== null || updating} onOpenChange={(open) => { if (!open) dismiss(); }}>
  <AlertDialog.Portal>
    <AlertDialog.Overlay class="fixed inset-0 z-40 bg-black/50" />
    <AlertDialog.Content class="fixed top-1/3 left-1/2 z-50 w-[480px] max-w-[90vw] -translate-x-1/2 rounded-xl border border-border bg-surface p-5 text-fg shadow-2xl">
      <AlertDialog.Title class="text-base font-semibold">{i18n.t(updating ? "updates.restart" : "app.quit")}</AlertDialog.Title>
      <AlertDialog.Description class="mt-2 text-sm text-fg">
        {i18n.t(count < 0 ? "app.unknown" : count === 1 ? "app.one" : "app.many", { count })}
        {#if updating}{i18n.t("updates.ask")}{/if}
      </AlertDialog.Description>
      <div class="mt-5 flex flex-wrap justify-end gap-2">
        <AlertDialog.Cancel class="btn">{i18n.t(updating ? "updates.later" : "common.cancel")}</AlertDialog.Cancel>
        {#if !updating}<AlertDialog.Action class="btn" onclick={() => void requestQuit("background")}>{i18n.t("app.background")}</AlertDialog.Action>{/if}
        <AlertDialog.Action class="btn btn-danger" onclick={() => updating ? void updates.install() : void requestQuit("quit")}>{i18n.t(updating ? "updates.update" : "app.confirm")}</AlertDialog.Action>
      </div>
    </AlertDialog.Content>
  </AlertDialog.Portal>
</AlertDialog.Root>
