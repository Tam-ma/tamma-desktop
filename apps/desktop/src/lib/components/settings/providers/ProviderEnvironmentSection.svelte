<!--
  Settings → the account → Environment: variables passed only to this account's agent when it
  starts (and to its limits check). Secret values go to the system keychain; once saved they
  are shown only as "Set", with Replace and Remove. A secret value is never sent back here.
  Known agents get friendly fields at the top (GLM: API key and base URL).
-->
<script lang="ts">
  import { plainText } from "../../../text-entry";
  import type { DaemonOp } from "../../../ipc/daemon-ops";
  import { daemon } from "../../../stores/daemon.svelte";
  import { t } from "../../../i18n/i18n.svelte";
  import { agentEnvFields, otherRows, validEnvName, type AccountEnvRow, type AgentEnvField } from "./accountEnvironment";
  import { normalizeProviderInstance, type ProviderInstance } from "./providerStatus";
  import { providerSettingsStore } from "./providerStore.svelte";

  let {
    instance,
    daemonOffline = false,
  }: {
    instance: ProviderInstance;
    daemonOffline?: boolean;
  } = $props();

  const rows = $derived(instance.environment ?? []);
  const fields = $derived(agentEnvFields(instance.driver));
  const others = $derived(otherRows(rows, instance.driver));

  /** Drafts by variable name: a plain value being edited, or a secret's new value. */
  let drafts = $state<Record<string, string>>({});
  /** Secret variables whose value is being replaced. */
  let replacing = $state<Record<string, boolean>>({});
  let busy = $state<string | null>(null);
  let error = $state<string | null>(null);
  let newName = $state("");
  let newValue = $state("");
  let newSecret = $state(true);

  $effect(() => {
    void instance.instanceId;
    drafts = {};
    replacing = {};
    error = null;
    // Nothing typed for one account is ever added to another.
    newName = "";
    newValue = "";
    newSecret = true;
  });

  function row(name: string): AccountEnvRow | undefined {
    return rows.find((r) => r.name.toUpperCase() === name.toUpperCase());
  }

  function plainDraft(name: string): string {
    return drafts[name] ?? row(name)?.value ?? "";
  }

  type EnvChange =
    | { op: "provider_account_env_set"; name: string; value: string; secret: boolean }
    | { op: "provider_account_env_remove"; name: string };

  async function run(name: string, change: EnvChange): Promise<boolean> {
    busy = name;
    error = null;
    const account = {
      instance_id: instance.instanceId,
      ...(instance.generation !== null ? { expected_generation: instance.generation } : {}),
    };
    try {
      const op: DaemonOp = { ...change, ...account };
      const raw = await daemon.request("daemon_call", { op });
      const updated = normalizeProviderInstance(raw);
      if (updated) providerSettingsStore.upsertInstance(updated);
      return true;
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
      return false;
    } finally {
      busy = null;
    }
  }

  async function save(name: string, value: string, secret: boolean): Promise<boolean> {
    const ok = await run(name, { op: "provider_account_env_set", name, value, secret });
    if (ok) {
      const { [name]: _draft, ...rest } = drafts;
      drafts = rest;
      const { [name]: _replacing, ...others } = replacing;
      replacing = others;
    }
    return ok;
  }

  async function remove(name: string): Promise<void> {
    if (await run(name, { op: "provider_account_env_remove", name })) {
      const { [name]: _draft, ...rest } = drafts;
      drafts = rest;
    }
  }

  async function add(): Promise<void> {
    const name = newName.trim();
    if (!validEnvName(name)) {
      error = t("accountEnv.badName");
      return;
    }
    if (await save(name, newValue, newSecret)) {
      newName = "";
      newValue = "";
      newSecret = true;
    }
  }

  function setDraft(name: string, value: string): void {
    drafts = { ...drafts, [name]: value };
  }

  function fieldLabel(field: AgentEnvField): string {
    return t(field.label);
  }
</script>

{#snippet secretRow(name: string, label: string)}
  {@const saved = row(name)?.secret === true}
  {#if saved && !replacing[name]}
    <div class="flex flex-wrap items-center gap-2" data-testid="account-env-secret-{name}">
      <span class="chip" data-testid="account-env-set-{name}">{t("accountEnv.set")}</span>
      <button type="button" class="btn btn-sm btn-ghost !h-7 text-xs" disabled={daemonOffline || busy !== null}
        data-testid="account-env-replace-{name}"
        onclick={() => (replacing = { ...replacing, [name]: true })}>{t("accountEnv.replace")}</button>
      <button type="button" class="btn btn-sm btn-ghost !h-7 text-xs text-muted" disabled={daemonOffline || busy !== null}
        data-testid="account-env-remove-{name}"
        onclick={() => void remove(name)}>{busy === name ? t("accountEnv.saving") : t("accountEnv.remove")}</button>
    </div>
  {:else}
    <form class="flex flex-wrap items-center gap-2" onsubmit={(e) => { e.preventDefault(); const v = drafts[name] ?? ""; if (v.trim()) void save(name, v, true); }}>
      <input {...plainText} type="password" class="field !h-8 min-w-52 flex-1 font-mono text-xs" autocomplete="off"
        aria-label={saved ? t("accountEnv.newValue", { name: label }) : label}
        placeholder={saved ? t("accountEnv.newValue", { name: label }) : t("accountEnv.notSet")}
        maxlength="16384"
        disabled={daemonOffline || busy !== null}
        data-testid="account-env-input-{name}"
        value={drafts[name] ?? ""}
        oninput={(e) => setDraft(name, e.currentTarget.value)} />
      <button type="submit" class="btn btn-sm !h-8 text-xs" disabled={daemonOffline || busy !== null || !(drafts[name] ?? "").trim()}
        data-testid="account-env-save-{name}">{busy === name ? t("accountEnv.saving") : t("accountEnv.save")}</button>
      {#if saved}
        <button data-testid="account-env-cancel-{name}" type="button" class="btn btn-sm btn-ghost !h-8 text-xs" disabled={busy !== null}
          onclick={() => { const { [name]: _r, ...rest } = replacing; replacing = rest; const { [name]: _d, ...drest } = drafts; drafts = drest; }}>{t("accountEnv.cancel")}</button>
      {/if}
    </form>
  {/if}
{/snippet}

{#snippet plainRow(name: string, label: string)}
  {@const saved = row(name)}
  <form class="flex flex-wrap items-center gap-2" onsubmit={(e) => { e.preventDefault(); void save(name, plainDraft(name), false); }}>
    <input {...plainText} type="text" class="field !h-8 min-w-52 flex-1 font-mono text-xs" maxlength="4096"
      aria-label={label}
      placeholder={t("accountEnv.notSet")}
      disabled={daemonOffline || busy !== null}
      data-testid="account-env-input-{name}"
      value={plainDraft(name)}
      oninput={(e) => setDraft(name, e.currentTarget.value)} />
    <button type="submit" class="btn btn-sm !h-8 text-xs"
      disabled={daemonOffline || busy !== null || plainDraft(name) === (saved?.value ?? "") || (!saved && !plainDraft(name).trim())}
      data-testid="account-env-save-{name}">{busy === name ? t("accountEnv.saving") : t("accountEnv.save")}</button>
    {#if saved}
      <button type="button" class="btn btn-sm btn-ghost !h-8 text-xs text-muted" disabled={daemonOffline || busy !== null}
        data-testid="account-env-remove-{name}"
        onclick={() => void remove(name)}>{t("accountEnv.remove")}</button>
    {/if}
  </form>
{/snippet}

<section class="flex flex-col gap-3 p-4" data-testid="account-env-section" aria-labelledby="account-env-title-{instance.instanceId}">
  <div>
    <p class="text-xs font-medium text-fg" id="account-env-title-{instance.instanceId}">{t("accountEnv.title")}</p>
    <p class="text-xs text-muted">{t("accountEnv.intro")}</p>
  </div>

  {#each fields as field (field.name)}
    <div class="flex flex-col gap-1" data-testid="account-env-field-{field.name}">
      <span class="text-2xs font-medium text-muted">{fieldLabel(field)} <code class="font-mono text-faint">{field.name}</code></span>
      <!-- A value saved as secret is shown as one, even for a field that is usually plain. -->
      {#if field.secret || row(field.name)?.secret}
        {@render secretRow(field.name, fieldLabel(field))}
      {:else}
        {@render plainRow(field.name, fieldLabel(field))}
      {/if}
    </div>
  {/each}

  {#if others.length > 0}
    <div class="flex flex-col gap-2" data-testid="account-env-list">
      {#if fields.length > 0}<p class="text-2xs font-medium text-muted">{t("accountEnv.other")}</p>{/if}
      {#each others as r (r.name)}
        <div class="flex flex-col gap-1" data-testid="account-env-row-{r.name}">
          <span class="text-2xs font-medium text-muted"><code class="font-mono">{r.name}</code>{#if r.secret} · {t("accountEnv.secret")}{/if}</span>
          {#if r.secret}
            {@render secretRow(r.name, r.name)}
          {:else}
            {@render plainRow(r.name, r.name)}
          {/if}
        </div>
      {/each}
    </div>
  {/if}

  <form class="flex flex-wrap items-end gap-2" data-testid="account-env-add"
    onsubmit={(e) => { e.preventDefault(); void add(); }}>
    <label class="flex min-w-40 flex-1 flex-col gap-1 text-xs">
      <span class="text-2xs font-medium text-muted">{t("accountEnv.name")}</span>
      <input {...plainText} type="text" class="field !h-8 font-mono text-xs" maxlength="128" autocomplete="off"
        disabled={daemonOffline || busy !== null} bind:value={newName} data-testid="account-env-new-name" />
    </label>
    <label class="flex min-w-40 flex-1 flex-col gap-1 text-xs">
      <span class="text-2xs font-medium text-muted">{t("accountEnv.value")}</span>
      <input {...plainText} type={newSecret ? "password" : "text"} class="field !h-8 font-mono text-xs" autocomplete="off"
        maxlength={newSecret ? 16384 : 4096}
        disabled={daemonOffline || busy !== null} bind:value={newValue} data-testid="account-env-new-value" />
    </label>
    <label class="flex items-center gap-1.5 pb-2 text-xs" title={t("accountEnv.secretHint")}>
      <input type="checkbox" bind:checked={newSecret} disabled={daemonOffline || busy !== null} data-testid="account-env-new-secret" />
      {t("accountEnv.secret")}
    </label>
    <button type="submit" class="btn btn-sm !h-8 text-xs" data-testid="account-env-new-add"
      disabled={daemonOffline || busy !== null || !newName.trim() || (newSecret && !newValue.trim())}>{t("accountEnv.add")}</button>
  </form>
  {#if newSecret}<p class="text-2xs text-faint">{t("accountEnv.secretHint")}</p>{/if}

  {#if error}
    <p class="text-xs text-danger" role="alert" data-testid="account-env-error">{error}</p>
  {/if}
</section>
