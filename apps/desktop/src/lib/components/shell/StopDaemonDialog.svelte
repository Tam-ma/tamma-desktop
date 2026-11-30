<!--
  Governed daemon stop (D5-1 AC3): separate from Quit UI, explicitly confirmed,
  reports busy work honestly, and surfaces the host's real outcome.
-->
<script lang="ts">
  import Icon from "../primitives/Icon.svelte";
  import { AlertDialog } from "bits-ui";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";

  const running = $derived(daemon.state.subThreads.filter((s) => s.status === "running" || s.status === "waiting").length);
  const busyProjects = $derived(daemon.state.projects.filter((p) => p.status !== "idle").length);
  let result = $state<string | null>(null);
  let busy = $state(false);

  async function confirmStop(): Promise<void> {
    busy = true;
    result = null;
    try {
      await daemon.request("stop_daemon", { confirmed: true });
      ui.stopDaemonOpen = false;
    } catch (e) {
      result = e instanceof Error ? e.message : String(e);
    } finally {
      busy = false;
    }
  }
</script>

<AlertDialog.Root bind:open={ui.stopDaemonOpen} onOpenChange={() => (result = null)}>
  <AlertDialog.Portal>
    <AlertDialog.Overlay class="fixed inset-0 z-40 bg-scrim" />
    <AlertDialog.Content class="dialog-surface fixed top-1/3 left-1/2 z-50 w-[440px] max-w-[90vw] -translate-x-1/2 p-6">
      <AlertDialog.Title class="flex items-center gap-2.5 text-base font-semibold"><Icon name="power" size={18} class="shrink-0 text-danger" />Stop all Tamma work?</AlertDialog.Title>
      <AlertDialog.Description class="mt-3 space-y-2 text-sm leading-relaxed text-muted">
        <span class="block">This pauses <strong class="font-semibold text-fg">everything Tamma is working on</strong>, including work started from the command line or your phone.</span>
        <span class="block">{busyProjects} active {busyProjects === 1 ? "project" : "projects"} and {running} {running === 1 ? "agent" : "agents"} running or waiting. Each one saves its progress before stopping.</span>
        <span class="block">To close only this window and keep work running, use <em>Quit TammaDesktop UI</em> instead.</span>
      </AlertDialog.Description>
      {#if result}<p class="mt-3 rounded-control bg-danger/10 px-3 py-2 text-xs text-danger" role="alert">{result}</p>{/if}
      <div class="mt-6 flex justify-end gap-2">
        <AlertDialog.Cancel class="btn">Keep running</AlertDialog.Cancel>
        <AlertDialog.Action class="btn btn-danger" disabled={busy} onclick={() => void confirmStop()}>
          {busy ? "Stopping…" : "Save progress and stop"}
        </AlertDialog.Action>
      </div>
    </AlertDialog.Content>
  </AlertDialog.Portal>
</AlertDialog.Root>
