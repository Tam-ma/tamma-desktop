<!--
  Legacy Export v1 importer: verify + dry run first (`import.legacy_v1`
  dry_run: true) to show the signed export's counts and planned actions, then
  commit, then work through the re-auth checklist — imported integrations
  never carry live credentials, so each needs a fresh sign-in.
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import { Dialog } from "bits-ui";
  import { normalizeImport, normalizeImportStatus, reauthProgress, type ImportResult, type ReauthItem } from "../../config/layers";
  import { daemon } from "../../stores/daemon.svelte";
  import Icon from "../primitives/Icon.svelte";

  let { open = $bindable(false) }: { open?: boolean } = $props();
  let path = $state("");
  let step = $state<"pick" | "preview" | "reauth">("pick");
  let preview = $state<ImportResult | null>(null);
  let reauth = $state<ReauthItem[]>([]);
  let busy = $state(false);
  let error = $state<string | null>(null);
  const progress = $derived(reauthProgress(reauth));

  function reset(): void {
    step = "pick";
    preview = null;
    reauth = [];
    error = null;
  }

  async function run(dryRun: boolean): Promise<void> {
    const archive = path.trim();
    if (!archive.startsWith("/") && !/^[A-Za-z]:[\\/]/.test(archive)) {
      error = i18n.t("import.pathError");
      return;
    }
    busy = true;
    error = null;
    try {
      const r = normalizeImport(await daemon.request("daemon_call", { op: { op: "import_legacy", archive_path: archive, dry_run: dryRun } }));
      if (dryRun) {
        preview = r;
        step = "preview";
      } else {
        reauth = r.reauth;
        step = "reauth";
        await refreshStatus();
      }
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      busy = false;
    }
  }

  async function refreshStatus(): Promise<void> {
    try {
      const st = normalizeImportStatus(await daemon.request("daemon_call", { op: { op: "import_status" } }));
      if (st.reauth.length) reauth = st.reauth;
    } catch {
      /* keep the commit result's checklist */
    }
  }

  async function complete(item: ReauthItem): Promise<void> {
    try {
      await daemon.request("daemon_call", { op: { op: "import_reauth_complete", requirement_id: item.id } });
      await refreshStatus();
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    }
  }
</script>

<Dialog.Root bind:open onOpenChange={(o) => !o && reset()}>
  <Dialog.Portal>
    <Dialog.Overlay class="fixed inset-0 z-40 bg-scrim" />
    <Dialog.Content class="fixed top-1/2 left-1/2 z-50 flex max-h-[85vh] w-[520px] max-w-[94vw] -translate-x-1/2 -translate-y-1/2 flex-col dialog-surface" data-testid="legacy-import">
      <div class="flex items-center gap-2 border-b border-line px-4 py-3">
        <Icon name="upload" size={16} class="text-faint" />
        <Dialog.Title class="flex-1 text-sm font-semibold">{i18n.t("import.title")}</Dialog.Title>
        <Dialog.Close class="icon-btn" aria-label={i18n.t("import.close")}><Icon name="x" size={15} /></Dialog.Close>
      </div>
      <div class="min-h-0 flex-1 overflow-y-auto px-4 py-3 text-[13px]">
        <ol class="mb-3 flex gap-3 text-2xs text-faint" aria-label={i18n.t("import.steps")}>
          <li class={step === "pick" ? "text-fg" : ""}>{i18n.t("import.step.check")}</li>
          <li class={step === "preview" ? "text-fg" : ""}>{i18n.t("import.step.import")}</li>
          <li class={step === "reauth" ? "text-fg" : ""}>{i18n.t("import.step.signIn")}</li>
        </ol>
        {#if step === "pick"}
          <Dialog.Description class="mb-2 text-muted">{i18n.t("import.checkBody")}</Dialog.Description>
          <input class="field font-mono text-xs" dir="ltr" placeholder="/full/path/to/export.tamma-export" bind:value={path} aria-label={i18n.t("import.pathLabel")} spellcheck="false" />
        {:else if step === "preview" && preview}
          <p class="flex items-center gap-1.5 {preview.verified ? 'text-ok' : 'text-danger'}"><Icon name="shield" size={14} />{preview.verified ? i18n.t("import.verified", { key: i18n.ltr(preview.keyId) }) : i18n.t("import.notVerified")}</p>
          <p class="mt-1 text-2xs text-faint">{i18n.t("import.exportId", { id: i18n.ltr(preview.exportId) })}</p>
          <ul class="mt-2 grid grid-cols-2 gap-1" data-testid="import-counts">
            {#each preview.counts as c (c.kind)}
              <li class="flex justify-between rounded-md bg-surface-2 px-2 py-1"><span class="text-muted"><bdi>{c.kind}</bdi></span><span class="tabular-nums">{i18n.number(c.count)}</span></li>
            {/each}
          </ul>
          {#if preview.planned.length}
            <h4 class="eyebrow mt-3 mb-1">{i18n.t("import.planned")}</h4>
            <ul class="flex flex-col gap-0.5 font-mono text-2xs" dir="ltr">
              {#each preview.planned as p (`${p.kind}:${p.id}`)}
                <li><span class="text-faint">{p.action}</span> {p.kind} {p.id}</li>
              {/each}
            </ul>
          {/if}
        {:else}
          <p class="mb-2 text-muted">{i18n.t("import.signInBody")} <span class="tabular-nums" data-testid="reauth-progress" dir="ltr">{progress.done}/{progress.total}</span></p>
          <ul class="flex flex-col gap-1" data-testid="reauth-list">
            {#each reauth as r (r.id)}
              <li class="flex items-center gap-2 rounded-md border border-line px-2 py-1.5">
                <Icon name={r.status === "completed" ? "checkCircle" : "key"} size={14} class={r.status === "completed" ? "text-ok" : "text-faint"} />
                <span class="min-w-0 flex-1 truncate"><bdi>{r.name}</bdi> <bdi class="text-2xs text-faint">{r.kind}</bdi></span>
                {#if r.status === "completed"}<span class="text-2xs text-ok">{i18n.t("common.done")}</span>{:else}<button type="button" class="btn btn-sm" onclick={() => void complete(r)}>{i18n.t("import.markSignedIn")}</button>{/if}
              </li>
            {:else}
              <li class="text-faint">{i18n.t("import.signInNone")}</li>
            {/each}
          </ul>
        {/if}
        {#if error}<p class="mt-2 text-danger" role="alert">{error}</p>{/if}
      </div>
      <div class="flex justify-end gap-2 border-t border-line px-4 py-3">
        {#if step === "pick"}
          <button type="button" class="btn btn-sm btn-primary" disabled={busy || !path.trim()} onclick={() => void run(true)}>{busy ? i18n.t("import.checking") : i18n.t("import.check")}</button>
        {:else if step === "preview"}
          <button type="button" class="btn btn-sm" onclick={reset}>{i18n.t("common.back")}</button>
          <button type="button" class="btn btn-sm btn-primary" disabled={busy || !preview?.verified} onclick={() => void run(false)}>{busy ? i18n.t("import.importing") : i18n.t("import.commit")}</button>
        {:else}
          <button type="button" class="btn btn-sm btn-primary" onclick={() => (open = false)}>{progress.complete ? i18n.t("common.done") : i18n.t("import.later")}</button>
        {/if}
      </div>
    </Dialog.Content>
  </Dialog.Portal>
</Dialog.Root>
