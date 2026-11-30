<!--
  Explicit confirmation dialog before revoking a paired phone (`device.revoke`).
  Uses bits-ui AlertDialog for accessible focus management and Escape handling.
-->
<script lang="ts">
  import { AlertDialog } from "bits-ui";
  import type { PairedDevice } from "../../../devices/model";
  import { i18n } from "../../../i18n/i18n.svelte";
  import Icon from "../../primitives/Icon.svelte";

  let {
    device = $bindable<PairedDevice | null>(null),
    busy = false,
    error = null,
    onConfirm,
  }: {
    device: PairedDevice | null;
    busy?: boolean;
    error?: string | null;
    onConfirm: (device: PairedDevice) => Promise<void>;
  } = $props();

  const open = $derived(device !== null);

  function handleOpenChange(next: boolean): void {
    if (!next && !busy) {
      device = null;
    }
  }
</script>

<AlertDialog.Root {open} onOpenChange={handleOpenChange}>
  <AlertDialog.Portal>
    <AlertDialog.Overlay class="fixed inset-0 z-40 bg-black/50" />
    <AlertDialog.Content
      class="fixed top-1/3 left-1/2 z-50 w-[440px] max-w-[90vw] -translate-x-1/2 rounded-xl border border-border bg-surface p-5 shadow-2xl"
      data-testid="revoke-device-dialog"
    >
      {#if device}
        <AlertDialog.Title class="flex items-center gap-2.5 text-base font-semibold text-fg">
          <span class="flex size-8 shrink-0 items-center justify-center rounded-lg bg-danger/15 text-danger">
            <Icon name="shield" size={16} />
          </span>
          <span class="min-w-0 truncate">{i18n.t("devices.revoke.title", { name: device.label })}</span>
        </AlertDialog.Title>
        <AlertDialog.Description class="mt-2.5 text-sm leading-relaxed text-muted">
          {i18n.t("devices.revoke.body")}
        </AlertDialog.Description>
        {#if error}
          <p class="mt-3 rounded-lg border border-danger/40 bg-danger/10 px-3 py-2 text-xs text-danger" role="alert">
            {error}
          </p>
        {/if}
        <div class="mt-5 flex justify-end gap-2">
          <AlertDialog.Cancel
            class="btn btn-sm"
            disabled={busy}
            data-testid="revoke-device-cancel"
          >
            {i18n.t("devices.revoke.cancel")}
          </AlertDialog.Cancel>
          <button
            type="button"
            class="btn btn-sm btn-danger"
            disabled={busy}
            data-testid="revoke-device-confirm"
            onclick={() => {
              if (device) void onConfirm(device);
            }}
          >
            {busy ? i18n.t("devices.list.revoking") : i18n.t("devices.revoke.confirm")}
          </button>
        </div>
      {/if}
    </AlertDialog.Content>
  </AlertDialog.Portal>
</AlertDialog.Root>
