<!--
  AccountSecrets: credential variables for one account (for example "GLM API key").
  Each value goes straight into this computer's keychain; the account keeps only a pointer,
  and Tamma passes the value to that tool when it starts. This page shows only that a value
  is set and its last 4 characters. Agents can never set, read or list these.
-->
<script lang="ts">
  import type { SecretEnvVar } from "../../../secrets/secrets";
  import { daemon } from "../../../stores/daemon.svelte";
  import { plainText } from "../../../text-entry";

  let {
    instanceId,
    revision = "",
    onchange,
  }: {
    instanceId: string;
    /** Changes when the account's secret variables change elsewhere (the Environment list). */
    revision?: string;
    /** Called after a key is added, replaced or removed here. */
    onchange?: () => void;
  } = $props();

  let vars = $state<SecretEnvVar[]>([]);
  let loaded = $state(false);
  let editing = $state<string | null>(null);
  let adding = $state(false);
  let newName = $state("");
  let value = $state("");
  let busy = $state(false);
  let error = $state<string | null>(null);

  const NAME = /^[A-Za-z_][A-Za-z0-9_]{0,127}$/;

  $effect(() => {
    const id = instanceId;
    void revision;
    void daemon
      .accountSecrets(id)
      .then((v) => {
        vars = v;
        loaded = true;
      })
      .catch(() => {
        loaded = true;
      });
  });

  function reset() {
    value = "";
    newName = "";
    editing = null;
    adding = false;
  }

  async function save(name: string) {
    if (!NAME.test(name) || !value.trim()) return;
    busy = true;
    error = null;
    const typed = value;
    value = "";
    try {
      vars = await daemon.setAccountSecret(instanceId, name, { value: typed });
      reset();
      onchange?.();
    } catch (e) {
      error = e instanceof Error ? e.message : "Could not save it.";
    } finally {
      busy = false;
    }
  }

  async function remove(name: string) {
    busy = true;
    error = null;
    try {
      vars = await daemon.removeAccountSecret(instanceId, name);
      onchange?.();
    } catch (e) {
      error = e instanceof Error ? e.message : "Could not remove it.";
    } finally {
      busy = false;
    }
  }
</script>

<div class="flex flex-col gap-2" data-testid="account-secrets">
  <p class="text-xs text-muted">Keys this tool needs, such as an API key. They are kept in this computer's keychain and given only to this tool when it starts.</p>
  {#each vars as v (v.name)}
    <div class="flex flex-wrap items-center gap-2 text-xs">
      <span class="font-mono text-fg">{v.name}</span>
      <span class="text-muted">{v.readable ? (v.last4 ? `Set, ends in ${v.last4}` : "Set") : "Set, but it can't be read right now"}</span>
      <span class="ml-auto flex gap-1">
        <button type="button" data-testid="account-secret-replace-{v.name}" class="btn btn-sm" disabled={busy} onclick={() => { reset(); editing = v.name; }}>Replace</button>
        <button type="button" data-testid="account-secret-remove-{v.name}" class="btn btn-sm btn-ghost" disabled={busy} onclick={() => void remove(v.name)}>Remove</button>
      </span>
    </div>
    {#if editing === v.name}
      <div class="flex gap-2">
        <input data-testid="account-secret-input-{v.name}" {...plainText} type="password" class="field h-8 flex-1 font-mono text-xs" placeholder="New value" autocomplete="off" aria-label={`New value for ${v.name}`} bind:value />
        <button type="button" data-testid="account-secret-save-{v.name}" class="btn btn-sm btn-primary" disabled={busy || !value.trim()} onclick={() => void save(v.name)}>Save</button>
        <button type="button" data-testid="account-secret-cancel-{v.name}" class="btn btn-sm" onclick={reset}>Cancel</button>
      </div>
    {/if}
  {/each}
  {#if adding}
    <div class="flex flex-wrap gap-2">
      <input data-testid="account-secret-new-name" {...plainText} class="field h-8 w-44 font-mono text-xs" placeholder="GLM_API_KEY" autocomplete="off" aria-label="Variable name" bind:value={newName} />
      <input data-testid="account-secret-new-value" {...plainText} type="password" class="field h-8 flex-1 font-mono text-xs" placeholder="Value" autocomplete="off" aria-label="Value" bind:value />
      <button type="button" data-testid="account-secret-new-save" class="btn btn-sm btn-primary" disabled={busy || !NAME.test(newName) || !value.trim()} onclick={() => void save(newName)}>Save</button>
      <button type="button" data-testid="account-secret-new-cancel" class="btn btn-sm" onclick={reset}>Cancel</button>
    </div>
  {:else if loaded}
    <button type="button" data-testid="account-secret-add" class="btn btn-sm self-start" onclick={() => { reset(); adding = true; }}>Add a key</button>
  {/if}
  {#if error}<p class="text-xs text-danger" role="alert">{error}</p>{/if}
</div>
