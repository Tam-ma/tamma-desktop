<!--
  Settings → Agents (AGENT-THREAD-MESSAGING.md §3.3 / §4.5):
  Local catalog toggles persisted via `config.set_local` under `agents.messaging`:
  - `enabled` (default true): Let agents message other threads
  - `cross_project` (default false): Allow cross-project messages
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import { untrack } from "svelte";
  import { daemon } from "../../stores/daemon.svelte";
  import Toggle from "../primitives/Toggle.svelte";

  let saving = $state<"enabled" | "cross_project" | null>(null);
  let error = $state<string | null>(null);
  let status = $state<string | null>(null);

  $effect(() => {
    untrack(() => {
      void daemon.loadAgentMessagingSettings().catch(() => {
        // Keep safe defaults (enabled: true, crossProject: false) if daemon is unavailable.
      });
    });
  });

  async function update(key: "enabled" | "cross_project", value: boolean): Promise<void> {
    saving = key;
    error = null;
    status = null;
    try {
      await daemon.setAgentMessaging(key, value);
      status = i18n.t("routing.applied");
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      saving = null;
    }
  }
</script>

<section class="card p-4" aria-label={i18n.t("agents.title")} data-testid="settings-agents">
  <div class="mb-2">
    <h3 class="text-sm font-semibold">{i18n.t("agents.title")}</h3>
    <p class="text-xs text-muted">{i18n.t("agents.messagingBody")}</p>
  </div>
  <Toggle
    label={i18n.t("agents.messaging.enabled")}
    hint={i18n.t("agents.messaging.enabledHint")}
    checked={daemon.state.agentMessaging.enabled}
    disabled={saving !== null}
    onchange={(v) => void update("enabled", v)}
  />
  <Toggle
    label={i18n.t("agents.messaging.crossProject")}
    hint={i18n.t("agents.messaging.crossProjectHint")}
    checked={daemon.state.agentMessaging.crossProject}
    disabled={saving !== null}
    onchange={(v) => void update("cross_project", v)}
  />
  {#if status}<p class="mt-1 text-xs text-ok" role="status" data-testid="agents-messaging-status">{status}</p>{/if}
  {#if error}<p class="mt-1 text-xs text-danger" role="alert" data-testid="agents-messaging-error">{error}</p>{/if}
</section>
