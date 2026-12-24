<!--
  D9-4 daemon-side Config Studio rail: the 4-layer catalog as tammad resolves
  it with per-field provenance badges, validation of the current TOML by
  tammad (`config.validate`, line-numbered), a step-by-step dry-run routing
  walk (`provider.routing.simulate`) and the Legacy Export v1 importer.
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import { fromToml } from "../../config/studio";
  import { untrack } from "svelte";
  import { LAYER_LABEL, LAYERS, normalizeProvenance, normalizeResolved, normalizeSimulation, normalizeValidation, PROVENANCE_FIELDS, type Provenance, type ResolvedConfig, type RouteSimulation, type ValidationResult } from "../../config/layers";
  import { daemon } from "../../stores/daemon.svelte";
  import Icon from "../primitives/Icon.svelte";
  import LegacyImportModal from "./LegacyImportModal.svelte";

  let { toml }: { toml: string } = $props();
  let resolved = $state<ResolvedConfig | null>(null);
  let prov = $state<Record<string, Provenance>>({});
  let validation = $state<ValidationResult | null>(null);
  let validating = $state(false);
  let error = $state<string | null>(null);
  let sim = $state<RouteSimulation | null>(null);
  let simRole = $state("coder");
  let simStep = $state(0);
  let importOpen = $state(false);

  async function load(): Promise<void> {
    try {
      resolved = normalizeResolved(await daemon.request("daemon_call", { op: { op: "config_resolve" } }));
      const entries = await Promise.all(
        PROVENANCE_FIELDS.map(async (f) => [f.path, normalizeProvenance(await daemon.request("daemon_call", { op: { op: "config_provenance", path: f.path } }))] as const),
      );
      prov = Object.fromEntries(entries);
      error = null;
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    }
  }
  $effect(() => {
    void daemon.state.config;
    untrack(() => void load());
  });

  async function validate(): Promise<void> {
    validating = true;
    try {
      const parsed = fromToml(toml);
      if (!parsed.config) {
        validation = {valid:false, digest:"", diagnostics:parsed.issues.map(i => ({
          severity:"error", code:"", path:i.path, message:i.message, line:i.line ?? null, layer:null,
        }))};
        return;
      }
      validation = normalizeValidation(await daemon.call({op:"config_validate", json:true,
        content:JSON.stringify({config:{autonomy:parsed.config.autonomy, studio:parsed.config}})}));
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      validating = false;
    }
  }

  async function simulate(): Promise<void> {
    try {
      sim = normalizeSimulation(await daemon.request("daemon_call", { op: { op: "routing_simulate", role: simRole } }));
      simStep = 0;
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    }
  }
  const current = $derived(sim ? (sim.steps[simStep] ?? null) : null);
</script>

<section class="card p-4" aria-label={i18n.t("layers.title")} data-testid="config-layers">
  <div class="mb-2 flex items-center gap-2">
    <h3 class="flex items-center gap-1.5 text-sm font-semibold"><Icon name="layers" size={14} class="text-faint" />{i18n.t("layers.title")}</h3>
    <button type="button" class="icon-btn ms-auto" aria-label={i18n.t("layers.reload")} onclick={() => void load()}><Icon name="refresh" size={13} /></button>
  </div>
  <ol class="mb-2 flex flex-wrap items-center gap-1 text-2xs" aria-label={i18n.t("layers.order")}>
    {#each LAYERS as l, i (l)}
      <li class="chip !h-5 {resolved?.layers.includes(l) ? '' : 'text-faint line-through'}">{i18n.t(LAYER_LABEL[l])}</li>
      {#if i < LAYERS.length - 1}<li aria-hidden="true" class="text-faint rtl:-scale-x-100">→</li>{/if}
    {/each}
  </ol>
  {#if resolved}<p class="mb-2 text-2xs text-faint">{i18n.t("layers.version", { version: resolved.generation })} · {resolved.valid ? i18n.t("layers.valid") : i18n.t("layers.invalid")}</p>{/if}
  <ul class="flex flex-col gap-1 text-xs" data-testid="provenance-list">
    {#each PROVENANCE_FIELDS as f (f.path)}
      {@const p = prov[f.path]}
      <li class="flex items-center gap-2">
        <span class="min-w-0 flex-1 truncate text-muted">{i18n.t(f.labelKey)}</span>
        <span class="max-w-24 truncate font-mono text-2xs" dir="ltr">{p?.chain.at(-1)?.value ?? "—"}</span>
        <span class="chip !h-5 text-2xs {p?.winning === 'builtin' || !p?.winning ? 'text-faint' : 'border-accent/40 text-accent-2'}" title={p ? p.chain.map((c) => i18n.t("layers.chainItem", { layer: i18n.t(LAYER_LABEL[c.layer]), value: i18n.ltr(c.value) })).join(" → ") : ""} data-testid="provenance-badge">{p?.winning ? i18n.t(LAYER_LABEL[p.winning]) : i18n.t("layers.unset")}</span>
      </li>
    {/each}
  </ul>
  <div class="mt-3 border-t border-line pt-3">
    <button type="button" class="btn btn-sm" disabled={validating || !toml} onclick={() => void validate()}><Icon name="shield" size={13} />{i18n.t("layers.check")}</button>
    {#if validation}
      {#if validation.valid && validation.diagnostics.length === 0}
        <p class="mt-1.5 text-xs text-ok" data-testid="daemon-validation">{i18n.t("layers.checkOk")}</p>
      {:else}
        <ul class="mt-1.5 space-y-0.5 text-xs" data-testid="daemon-validation">
          {#each validation.diagnostics as d, i (i)}
            <li class="flex gap-2 {d.severity === 'error' ? 'text-danger' : 'text-warn'}"><span class="font-mono text-faint">{d.line ? i18n.t("studio.line", { line: d.line }) : "—"}</span><span>{#if d.path}<bdi class="font-mono">{d.path}</bdi>: {/if}{d.message}</span></li>
          {/each}
        </ul>
      {/if}
    {/if}
  </div>
  {#if error}<p class="mt-2 text-xs text-warn" role="alert">{error}</p>{/if}
</section>

<section class="card p-4" aria-label={i18n.t("layers.preview")} data-testid="dry-run">
  <h3 class="mb-2 flex items-center gap-1.5 text-sm font-semibold"><Icon name="route" size={14} class="text-faint" />{i18n.t("layers.preview")}</h3>
  <div class="flex items-center gap-2">
    <select class="field !h-7 !w-auto !py-0 text-xs" bind:value={simRole} aria-label={i18n.t("order.role")}>
      <option value="coder">{i18n.t("role.coder")}</option><option value="reviewer">{i18n.t("role.reviewer")}</option><option value="planner">{i18n.t("role.planner")}</option>
    </select>
    <button type="button" class="btn btn-sm" onclick={() => void simulate()}>{i18n.t("layers.previewRun")}</button>
  </div>
  {#if sim && current}
    <div class="mt-2 rounded-lg bg-surface-2 p-2 text-xs" data-testid="dry-run-step">
      <p class="text-2xs text-faint">{i18n.t("layers.step", { step: simStep + 1, total: sim.steps.length, position: current.position })}</p>
      <p class="font-medium"><bdi>{current.account}</bdi> <span class="font-mono text-2xs text-muted" dir="ltr">{current.model}</span></p>
      <p class={current.chosen ? "text-accent-2" : current.eligible ? "text-ok" : "text-faint"}>{current.chosen ? i18n.t("layers.stepChosen") : current.eligible ? i18n.t("layers.stepEligible") : i18n.t("layers.stepSkipped", { reason: current.reasons.join(", ") || i18n.t("order.excluded") })}</p>
    </div>
    <div class="mt-2 flex gap-1.5">
      <button type="button" class="btn btn-sm" disabled={simStep === 0} onclick={() => (simStep -= 1)}>{i18n.t("common.back")}</button>
      <button type="button" class="btn btn-sm" disabled={simStep >= sim.steps.length - 1} onclick={() => (simStep += 1)}>{i18n.t("layers.nextStep")}</button>
      <span class="ms-auto self-center text-2xs text-faint">{sim.status === "selected" || sim.status === "switched" || sim.status === "suspended" ? i18n.t(`layers.status.${sim.status}`) : sim.status}</span>
    </div>
  {/if}
</section>

<section class="card p-4" aria-label={i18n.t("import.title")}>
  <h3 class="mb-1 text-sm font-semibold">{i18n.t("import.title")}</h3>
  <p class="mb-2 text-xs text-muted">{i18n.t("import.blurb")}</p>
  <button type="button" class="btn btn-sm" onclick={() => (importOpen = true)}><Icon name="upload" size={13} />{i18n.t("import.open")}</button>
</section>

<LegacyImportModal bind:open={importOpen} />
