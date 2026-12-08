<!--
  Settings → Automation → Environments: label each server, cluster, database and
  connector account with where it runs. Anything without a label counts as
  production. Labels are kept in Tamma's own state, so agents can't change them.
  Below them sit the approval decisions Tamma remembers per project, which never
  get past these access rules.
-->
<script lang="ts">
  import { plainText } from "../../text-entry";
  import { untrack } from "svelte";
  import { i18n } from "../../i18n/i18n.svelte";
  import type { MessageKey } from "../../i18n/catalog.en";
  import { daemon } from "../../stores/daemon.svelte";
  import ApprovalMemoryPanel from "./ApprovalMemoryPanel.svelte";
  import { ENVIRONMENTS, TARGET_KINDS, addDatabase, parseTargets, toLabels, type EnvTarget, type Environment, type TargetKind } from "../../settings/environments";

  let targets = $state<EnvTarget[]>([]);
  let loading = $state(true);
  let saving = $state(false);
  let dirty = $state(false);
  let error = $state<string | null>(null);
  let status = $state<string | null>(null);
  let newDb = $state("");

  const KIND_KEY: Record<TargetKind, MessageKey> = {
    connector: "environments.kind.connector",
    ssh: "environments.kind.ssh",
    kube: "environments.kind.kube",
    db: "environments.kind.db",
  };
  const ENV_KEY: Record<Environment, MessageKey> = {
    local: "environments.env.local",
    dev: "environments.env.dev",
    qa: "environments.env.qa",
    staging: "environments.env.staging",
    prod: "environments.env.prod",
  };

  async function load(): Promise<void> {
    loading = true;
    error = null;
    try {
      targets = parseTargets(await daemon.call({ op: "governance_environments_list" }));
      dirty = false;
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    untrack(() => void load());
  });

  function edit(t: EnvTarget, patch: Partial<Pick<EnvTarget, "environment" | "read_only_role" | "redacting">>): void {
    targets = targets.map((x) => (x.kind === t.kind && x.name === t.name ? { ...x, ...patch, labeled: true } : x));
    dirty = true;
    status = null;
  }

  function add(): void {
    const before = targets.length;
    targets = addDatabase(targets, newDb);
    if (targets.length > before) {
      dirty = true;
      newDb = "";
    }
  }

  async function save(): Promise<void> {
    saving = true;
    error = null;
    status = null;
    try {
      targets = parseTargets(await daemon.call({ op: "governance_environments_set", targets: toLabels(targets) }));
      dirty = false;
      status = i18n.t("environments.saved");
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      saving = false;
    }
  }
</script>

<div class="mx-auto flex max-w-[44rem] flex-col gap-3 px-6 pb-6" data-testid="settings-environments">
  <p class="rounded-card bg-surface-2 px-4 py-3 text-xs leading-relaxed text-muted">{i18n.t("environments.intro")}</p>

  {#if loading}
    <p class="px-1 text-xs text-muted" role="status">{i18n.t("environments.loading")}</p>
  {:else}
    {#each TARGET_KINDS as kind (kind)}
      {@const rows = targets.filter((t) => t.kind === kind)}
      {#if rows.length > 0 || kind === "db"}
        <section class="card p-4" aria-label={i18n.t(KIND_KEY[kind])} data-testid="environments-{kind}">
          <h3 class="mb-1 text-[13px] font-medium">{i18n.t(KIND_KEY[kind])}</h3>
          {#if rows.length === 0}
            <p class="text-xs text-muted">{i18n.t("environments.noDatabases")}</p>
          {/if}
          <ul class="divide-y divide-line">
            {#each rows as t (t.name)}
              <li class="flex flex-wrap items-center justify-between gap-x-4 gap-y-2 py-2" data-testid="environments-row">
                <div class="min-w-0 flex-1 basis-48">
                  <p class="truncate font-mono text-xs" dir="ltr">{t.name}</p>
                  {#if t.detail}<p class="truncate text-2xs text-faint">{t.detail}</p>{/if}
                  {#if !t.labeled}<p class="text-2xs text-faint">{i18n.t("environments.unlabeled")}</p>{/if}
                </div>
                <select
                  class="field max-w-[9rem] text-xs"
                  aria-label={i18n.t("environments.envFor", { name: t.name })}
                  data-testid="environments-env-{t.name}"
                  value={t.environment}
                  disabled={saving}
                  onchange={(e) => edit(t, { environment: (e.currentTarget as HTMLSelectElement).value as Environment })}
                >
                  {#each ENVIRONMENTS as env (env)}
                    <option value={env}>{i18n.t(ENV_KEY[env])}</option>
                  {/each}
                </select>
                <label class="flex items-center gap-1.5 text-xs">
                  <input type="checkbox" checked={t.read_only_role} disabled={saving} data-testid="environments-read-only-{t.name}" onchange={(e) => edit(t, { read_only_role: (e.currentTarget as HTMLInputElement).checked })} />
                  {i18n.t("environments.readOnlyRole")}
                </label>
                <label class="flex items-center gap-1.5 text-xs">
                  <input type="checkbox" checked={t.redacting} disabled={saving} data-testid="environments-redacting-{t.name}" onchange={(e) => edit(t, { redacting: (e.currentTarget as HTMLInputElement).checked })} />
                  {i18n.t("environments.redacting")}
                </label>
              </li>
            {/each}
          </ul>
          {#if kind === "db"}
            <form class="mt-2 flex gap-2" onsubmit={(e) => { e.preventDefault(); add(); }}>
              <input {...plainText} class="field flex-1 text-xs" dir="ltr" maxlength="256" placeholder={i18n.t("environments.dbPlaceholder")} aria-label={i18n.t("environments.addDb")} bind:value={newDb} data-testid="environments-db-name" />
              <button type="submit" class="btn btn-sm" disabled={!newDb.trim() || saving} data-testid="environments-db-add">{i18n.t("environments.addDb")}</button>
            </form>
          {/if}
        </section>
      {/if}
    {/each}
    <div class="flex items-center justify-end gap-3">
      {#if status}<span class="text-xs text-muted" role="status">{status}</span>{/if}
      <button type="button" class="btn btn-sm btn-primary" disabled={!dirty || saving} onclick={() => void save()} data-testid="environments-save">{i18n.t("environments.save")}</button>
    </div>
  {/if}
  {#if error}<p class="px-1 text-xs text-danger" role="alert">{error}</p>{/if}

  <ApprovalMemoryPanel />
</div>
