<!--
  Settings → Automation → Sites and secrets: local servers (action `net.listen.local`). On by default
  and never asked: every agent command may run local servers and reach them. Off restores the
  plain sandbox: no command listens. Only the person changes it; tammad refuses agents and the CLI.
-->
<script lang="ts">
  import { onMount } from "svelte";
  import { i18n } from "../../i18n/i18n.svelte";
  import { daemon } from "../../stores/daemon.svelte";
  import { parseLocalServer, type LocalServerSetting } from "../../settings/local-server";

  let setting = $state<LocalServerSetting | null>(null);
  let busy = $state(false);
  let error = $state<string | null>(null);

  async function run(op: Parameters<typeof daemon.call>[0]): Promise<void> {
    busy = true;
    error = null;
    try {
      setting = parseLocalServer(await daemon.call(op));
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      busy = false;
    }
  }

  onMount(() => void run({ op: "sandbox_local_server_get" }));
</script>

<section class="card p-4" aria-labelledby="local-server-heading" data-testid="settings-local-server">
  <h3 id="local-server-heading" class="mb-1 text-[13px] font-medium">{i18n.t("localServer.title")}</h3>
  {#if setting?.reach === "host_loopback" || setting?.reach === "private"}
    <label class="flex items-start gap-2 text-xs">
      <input type="checkbox" class="mt-0.5" checked={setting.enabled} disabled={busy} data-testid="local-server-toggle" onchange={(e) => void run({ op: "sandbox_local_server_set", enabled: e.currentTarget.checked })} />
      <span>{i18n.t("localServer.toggle")}</span>
    </label>
    <p class="mt-1 text-xs text-muted" data-testid="local-server-reach">{i18n.t(setting.reach === "private" ? "localServer.private" : "localServer.exposure")}</p>
  {:else if setting}
    <p class="text-xs text-muted" data-testid="local-server-unsupported">{i18n.t("localServer.unsupported")}</p>
  {/if}
  {#if error}<p class="mt-1 text-xs text-danger" role="alert">{error}</p>{/if}
</section>
