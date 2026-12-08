<!--
  Settings → Automation → Messaging (AGENT-THREAD-MESSAGING.md §3.3 / §4.5):
  Local catalog toggles persisted via `config.set_local` under `agents.messaging`:
  - `enabled` (default true): Let agents message other threads
  - `cross_project` (default false): Allow cross-project messages
-->
<script lang="ts">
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
      status = `Saved agents.messaging.${key} = ${String(value)}.`;
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      saving = null;
    }
  }
</script>

<section class="card p-4" aria-label="Agents" data-testid="settings-agents">
  <div class="mb-2">
    <h3 class="text-sm font-semibold">Agents</h3>
    <p class="text-xs text-muted">Thread-to-thread agent messaging (<code class="font-mono">agents.messaging</code>, local layer).</p>
  </div>
  <Toggle
    testId="agents-messaging-enabled"
    label="Let agents message other threads"
    hint="Injects tamma_thread_send and tamma_thread_wait into agent turns (default on)."
    checked={daemon.state.agentMessaging.enabled}
    disabled={saving !== null}
    onchange={(v) => void update("enabled", v)}
  />
  <Toggle
    testId="agents-messaging-cross-project"
    label="Allow cross-project messages"
    hint="Permits agent sends across different projects when governance also allows them (default off)."
    checked={daemon.state.agentMessaging.crossProject}
    disabled={saving !== null}
    onchange={(v) => void update("cross_project", v)}
  />
  {#if status}<p class="mt-1 text-xs text-ok" role="status" data-testid="agents-messaging-status">{status}</p>{/if}
  {#if error}<p class="mt-1 text-xs text-danger" role="alert" data-testid="agents-messaging-error">{error}</p>{/if}
</section>
