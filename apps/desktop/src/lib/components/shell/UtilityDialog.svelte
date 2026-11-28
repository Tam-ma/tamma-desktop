<script lang="ts">
  import { Dialog } from "bits-ui";
  import type { CloseBehavior } from "../../ipc/types";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";

  const titles = { settings: "Settings · Config Studio", usage: "Usage & Quotas", tasks: "Tasks" } as const;
  let closeMsg = $state<string | null>(null);

  async function setClose(behavior: CloseBehavior): Promise<void> {
    closeMsg = null;
    try {
      const applied = await daemon.request("set_close_behavior", { behavior });
      closeMsg = `Closing the window will now ${applied === "hide" ? "hide it" : "destroy the webview"}; work keeps running.`;
    } catch (e) {
      closeMsg = e instanceof Error ? e.message : String(e);
    }
  }

  const q = $derived(daemon.state.quota);
  const fmt = (v: number | null) => (v === null ? "unknown (probing)" : `${v}%`);
</script>

<Dialog.Root open={ui.utility !== null} onOpenChange={(o) => !o && (ui.utility = null)}>
  <Dialog.Portal>
    <Dialog.Overlay class="fixed inset-0 z-40 bg-black/40" />
    <Dialog.Content class="fixed top-1/4 left-1/2 z-50 w-[480px] max-w-[90vw] -translate-x-1/2 rounded-lg border border-border bg-surface p-5 text-sm shadow-2xl">
      {#if ui.utility}
        <Dialog.Title class="text-base font-semibold">{titles[ui.utility]}</Dialog.Title>
        {#if ui.utility === "settings"}
          <div class="mt-3 space-y-3">
            <label class="flex items-center gap-2">
              <input type="checkbox" checked={ui.autoOpen} onchange={(e) => ui.setAutoOpen(e.currentTarget.checked)} />
              Auto-open the right pane on new Lawh decisions, previews and simulators
            </label>
            <fieldset class="space-y-1">
              <legend class="text-muted">When I close the window</legend>
              <button type="button" class="mr-2 rounded border border-border px-2 py-1" onclick={() => void setClose("hide")}>Hide (instant reopen)</button>
              <button type="button" class="rounded border border-border px-2 py-1" onclick={() => void setClose("destroy")}>Destroy webview (save memory)</button>
              {#if closeMsg}<p class="text-xs text-muted" role="status">{closeMsg}</p>{/if}
            </fieldset>
            <p class="text-xs text-muted">The full progressive Config Studio lands with epic D9.</p>
          </div>
        {:else if ui.utility === "usage"}
          <dl class="mt-3 grid grid-cols-2 gap-y-1 text-xs">
            <dt class="text-muted">Provider</dt><dd>{q.provider} · {q.account}</dd>
            <dt class="text-muted">Session window</dt><dd>{fmt(q.sessionPct)}</dd>
            <dt class="text-muted">Weekly window</dt><dd>{fmt(q.weeklyPct)}</dd>
            <dt class="text-muted">State</dt><dd>{q.level}</dd>
          </dl>
        {:else}
          <p class="mt-3 text-xs text-muted">Linear / GitHub / Jira task intake lands with the source-control connectors epic.</p>
        {/if}
        <Dialog.Close class="mt-5 rounded-md border border-border px-3 py-1.5">Close</Dialog.Close>
      {/if}
    </Dialog.Content>
  </Dialog.Portal>
</Dialog.Root>
