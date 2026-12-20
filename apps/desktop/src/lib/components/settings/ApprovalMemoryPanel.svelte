<!--
  Settings → Automation → Environments, below the environment labels: every approval decision Tamma
  remembers, in every project. Each row shows the command shape, whether it is always allowed or
  always refused, who decided (the person or the Orchestrator), when, the request it came from and
  the project. Remove makes Tamma ask again for that shape; tammad records the removal.
-->
<script lang="ts">
  import { untrack } from "svelte";
  import { i18n } from "../../i18n/i18n.svelte";
  import { daemon } from "../../stores/daemon.svelte";
  import { parseApprovalMemory, type RememberedDecision } from "../../settings/approval-memory";

  let entries = $state<RememberedDecision[]>([]);
  let loading = $state(true);
  let busy = $state<string | null>(null);
  let error = $state<string | null>(null);

  const sorted = $derived([...entries].sort((a, b) => b.decidedAt.localeCompare(a.decidedAt)));

  function projectName(id: string): string {
    return daemon.state.projects.find((p) => p.id === id)?.name ?? id;
  }

  function when(iso: string): string {
    const at = new Date(iso);
    if (Number.isNaN(at.getTime())) return iso;
    return at.toLocaleString(i18n.locale === "ar" ? "ar-u-nu-latn" : "en-GB", { dateStyle: "medium", timeStyle: "short" });
  }

  async function load(): Promise<void> {
    loading = true;
    error = null;
    try {
      entries = parseApprovalMemory(await daemon.call({ op: "governance_memory_list" }));
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    untrack(() => void load());
  });

  async function remove(entry: RememberedDecision): Promise<void> {
    busy = entry.entryId;
    error = null;
    try {
      await daemon.call({ op: "governance_memory_remove", entry_id: entry.entryId });
      entries = entries.filter((e) => e.entryId !== entry.entryId);
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      busy = null;
    }
  }
</script>

<section class="card p-4" aria-label={i18n.t("approvalMemory.title")} data-testid="approval-memory">
  <h3 class="mb-1 text-[13px] font-medium">{i18n.t("approvalMemory.title")}</h3>
  <p class="mb-2 text-xs text-muted">{i18n.t("approvalMemory.intro")}</p>
  {#if loading && entries.length === 0}
    <p class="text-xs text-muted" role="status">{i18n.t("approvalMemory.loading")}</p>
  {:else if entries.length === 0}
    <p class="text-xs text-muted">{i18n.t("approvalMemory.none")}</p>
  {/if}
  <ul class="divide-y divide-line">
    {#each sorted as e (e.entryId)}
      <li class="flex flex-wrap items-center justify-between gap-x-3 gap-y-1 py-2" data-testid="approval-memory-row" data-source={e.source}>
        <div class="min-w-0 flex-1 basis-48">
          <p class="font-mono text-xs break-all" dir="ltr" data-testid="approval-memory-shape">{e.shape}</p>
          <p class="text-2xs text-faint">
            <span class="sr-only">{i18n.t("approvalMemory.decidedBy")}</span>
            <!-- The Orchestrator's own label (the Roles card's name for it), so its decisions read apart from yours. -->
            <span class="rounded px-1 font-medium {e.source === 'orchestrator' ? 'bg-info/10 text-info' : 'bg-surface-2 text-fg'}" title={e.decidedBy || undefined} data-testid="approval-memory-source">
              {i18n.t(e.source === "orchestrator" ? "roles.orchestrator" : "approvalMemory.byPerson")}
            </span>
            · {when(e.decidedAt)} · {projectName(e.projectId)}
            {#if e.sourceRequestId}
              · {i18n.t("approvalMemory.request")} <span class="font-mono" dir="ltr">{e.sourceRequestId}</span>
            {/if}
          </p>
        </div>
        <span class="text-2xs {e.decision === 'deny' ? 'text-danger' : 'text-ok'}" data-testid="approval-memory-decision">
          {i18n.t(e.decision === "deny" ? "approvalMemory.deny" : "approvalMemory.allow")}
        </span>
        <button type="button" class="btn btn-sm" disabled={busy !== null} aria-label={i18n.t("approvalMemory.removeFor", { shape: e.shape })} data-testid="approval-memory-remove" onclick={() => void remove(e)}>
          {busy === e.entryId ? i18n.t("approvalMemory.removing") : i18n.t("approvalMemory.remove")}
        </button>
      </li>
    {/each}
  </ul>
  {#if error}<p class="mt-1 text-xs text-danger" role="alert">{error}</p>{/if}
</section>
