<!--
  The installed agy version, a hint when the public changelog lists a newer one, and an
  "Update agy" button. Tamma starts agy with automatic updates off, so agy is updated only
  when the person presses the button (`agy update`, run by tammad).
-->
<script lang="ts">
  import { onMount } from "svelte";
  import { daemon } from "../../../stores/daemon.svelte";
  import { i18n } from "../../../i18n/i18n.svelte";
  import { obj, sOrNull } from "../../../ipc/daemon-ops";
  import Icon from "../../primitives/Icon.svelte";

  let {
    instanceId,
    daemonOffline = false,
    onUpdated,
  }: { instanceId: string; daemonOffline?: boolean; onUpdated?: (() => Promise<void>) | undefined } = $props();

  // Shown once agy answers: an account on another program has nothing to update here.
  let available = $state(false);
  let installed = $state<string | null>(null);
  let listed = $state<string | null>(null);
  let newer = $state(false);
  let busy = $state(false);
  let updatedTo = $state<string | null>(null);
  let error = $state<string | null>(null);

  function apply(v: Record<string, unknown>): void {
    installed = sOrNull(v["installed"]);
    listed = sOrNull(v["latest_listed"]);
    newer = v["newer_listed"] === true;
  }

  // The installed version comes at once; the newest listed one may need reading the web, so it
  // loads on its own afterwards and never holds up the version.
  async function load(): Promise<void> {
    let hintRead = false;
    try {
      const v = obj(await daemon.request("daemon_call", { op: { op: "provider_agy_version", instance_id: instanceId } }));
      apply(v);
      hintRead = v["hint_read"] === true;
      available = true;
    } catch {
      // Without agy there is nothing to show; the sign-in row already says why.
      return;
    }
    if (hintRead) return;
    try {
      apply(obj(await daemon.request("daemon_call", { op: { op: "provider_agy_hint", instance_id: instanceId } })));
    } catch {
      // Only a hint: without it, the version and the button still show.
    }
  }

  onMount(() => {
    if (!daemonOffline) void load();
  });

  async function update(): Promise<void> {
    busy = true;
    error = null;
    updatedTo = null;
    try {
      const v = obj(await daemon.request("daemon_call", { op: { op: "provider_agy_update", instance_id: instanceId } }));
      updatedTo = sOrNull(v["installed"]) ?? installed;
      await load();
      await onUpdated?.();
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      busy = false;
    }
  }
</script>

{#if available}
<div class="flex flex-wrap items-center gap-x-2 gap-y-1 text-xs" data-testid="agy-updates">
  {#if installed}
    <span class="font-mono text-muted" data-testid="agy-version">{i18n.t("agy.version", { version: installed })}</span>
  {/if}
  {#if newer && listed}
    <span class="text-accent" data-testid="agy-newer">{i18n.t("agy.newer", { version: listed })}</span>
  {/if}
  <button type="button" class="btn btn-sm btn-ghost" disabled={daemonOffline || busy} data-testid="agy-update-btn" onclick={() => void update()}>
    <Icon name="refresh" size={12} />{busy ? i18n.t("agy.updating") : i18n.t("agy.update")}
  </button>
  <span class="text-2xs text-faint">{i18n.t("agy.updateNote")}</span>
  {#if updatedTo}
    <span class="text-ok" role="status" data-testid="agy-updated">{i18n.t("agy.updated", { version: updatedTo })}</span>
  {/if}
  {#if error}
    <span class="text-danger" role="alert">{i18n.t("agy.updateFailed", { reason: error })}</span>
  {/if}
</div>
{/if}
