<!--
  About → Details: the background service that runs the work. Its version (and whether it is
  this app's own), whether it runs, whether this app is connected to it and holds its session,
  and how long it has been up — so a service left from another version is visible. For support
  only; no paths or accounts.
-->
<script lang="ts">
  import { onMount } from "svelte";
  import type { ServiceInfo } from "../../ipc/types";
  import { serviceStateText, uptimeText } from "../../settings/service";
  import { daemon } from "../../stores/daemon.svelte";

  let info = $state<ServiceInfo | null>(null);
  let failed = $state(false);

  onMount(() => {
    daemon
      .request("daemon_service_info", {})
      .then((next) => (info = next))
      .catch(() => (failed = true));
  });
</script>

{#if info}
  <dl class="mt-1.5 flex flex-col gap-0.5" data-testid="service-details">
    <div>
      <dt class="inline">Service</dt>
      <dd class="inline font-mono" data-testid="service-version">{info.version ?? "unknown"}</dd>
      {#if info.matchesApp === false}
        <dd class="inline text-warn" data-testid="service-mismatch">· not this app's version ({info.appVersion})</dd>
      {/if}
    </div>
    <div>
      <dt class="inline">State</dt>
      <dd class="inline" data-testid="service-state">{serviceStateText(info)}</dd>
    </div>
    {#if info.uptimeMs !== null}
      <div>
        <dt class="inline">Up for</dt>
        <dd class="inline" data-testid="service-uptime">{uptimeText(info.uptimeMs)}</dd>
      </div>
    {/if}
  </dl>
{:else if failed}
  <p class="mt-1.5" data-testid="service-details-unavailable">Service details are unavailable.</p>
{/if}
