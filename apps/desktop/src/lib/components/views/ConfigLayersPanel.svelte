<!--
  D9-4 daemon-side Config Studio rail: the 4-layer catalog as tammad resolves
  it with per-field provenance badges, validation of the current TOML by
  tammad (`config.validate`, line-numbered), a step-by-step dry-run routing
  walk (`provider.routing.simulate`) and the Legacy Export v1 importer.
-->
<script lang="ts">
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

<section class="card p-4" aria-label="Layers and provenance" data-testid="config-layers">
  <div class="mb-2 flex items-center gap-2">
    <h3 class="flex items-center gap-1.5 text-sm font-semibold"><Icon name="layers" size={14} class="text-faint" />Layers &amp; provenance</h3>
    <button type="button" class="icon-btn ml-auto" aria-label="Reload resolved config" onclick={() => void load()} data-testid="layers-reload"><Icon name="refresh" size={13} /></button>
  </div>
  <ol class="mb-2 flex flex-wrap items-center gap-1 text-2xs" aria-label="Layer order, lowest first">
    {#each LAYERS as l, i (l)}
      <li class="chip !h-5 {resolved?.layers.includes(l) ? '' : 'text-faint line-through'}">{LAYER_LABEL[l]}</li>
      {#if i < LAYERS.length - 1}<li aria-hidden="true" class="text-faint">→</li>{/if}
    {/each}
  </ol>
  {#if resolved}<p class="mb-2 text-2xs text-faint">Generation {resolved.generation} · {resolved.valid ? "valid" : "invalid"}</p>{/if}
  <ul class="flex flex-col gap-1 text-xs" data-testid="provenance-list">
    {#each PROVENANCE_FIELDS as f (f.path)}
      {@const p = prov[f.path]}
      <li class="flex items-center gap-2">
        <span class="min-w-0 flex-1 truncate text-muted">{f.label}</span>
        <span class="max-w-24 truncate font-mono text-2xs">{p?.chain.at(-1)?.value ?? "—"}</span>
        <span class="chip !h-5 text-2xs {p?.winning === 'builtin' || !p?.winning ? 'text-faint' : 'border-accent/40 text-accent-2'}" title={p ? p.chain.map((c) => `${LAYER_LABEL[c.layer]}: ${c.value}`).join(" → ") : ""} data-testid="provenance-badge">{p?.winning ? LAYER_LABEL[p.winning] : "unset"}</span>
      </li>
    {/each}
  </ul>
  <div class="mt-3 border-t border-line pt-3">
    <button type="button" class="btn btn-sm" disabled={validating || !toml} onclick={() => void validate()} data-testid="layers-validate"><Icon name="shield" size={13} />Check this configuration</button>
    {#if validation}
      {#if validation.valid && validation.diagnostics.length === 0}
        <p class="mt-1.5 text-xs text-ok" data-testid="daemon-validation">This configuration is valid</p>
      {:else}
        <ul class="mt-1.5 space-y-0.5 text-xs" data-testid="daemon-validation">
          {#each validation.diagnostics as d, i (i)}
            <li class="flex gap-2 {d.severity === 'error' ? 'text-danger' : 'text-warn'}"><span class="font-mono text-faint">{d.line ? `L${d.line}` : "—"}</span><span>{d.path ? `${d.path}: ` : ""}{d.message}</span></li>
          {/each}
        </ul>
      {/if}
    {/if}
  </div>
  {#if error}<p class="mt-2 text-xs text-warn" role="alert">{error}</p>{/if}
</section>

<section class="card p-4" aria-label="Dry-run routing" data-testid="dry-run">
  <h3 class="mb-2 flex items-center gap-1.5 text-sm font-semibold"><Icon name="route" size={14} class="text-faint" />Dry-run routing</h3>
  <div class="flex items-center gap-2">
    <select class="field !h-7 !w-auto !py-0 text-xs" bind:value={simRole} aria-label="Role to simulate" data-testid="layers-sim-role">
      <option value="coder">coder</option><option value="reviewer">reviewer</option><option value="planner">planner</option>
    </select>
    <button type="button" class="btn btn-sm" onclick={() => void simulate()} data-testid="layers-simulate">Simulate</button>
  </div>
  {#if sim && current}
    <div class="mt-2 rounded-lg bg-surface-2 p-2 text-xs" data-testid="dry-run-step">
      <p class="text-2xs text-faint">Step {simStep + 1} of {sim.steps.length} · position {current.position}</p>
      <p class="font-medium">{current.account} <span class="font-mono text-2xs text-muted">{current.model}</span></p>
      <p class={current.chosen ? "text-accent-2" : current.eligible ? "text-ok" : "text-faint"}>{current.chosen ? "Selected — routing stops here" : current.eligible ? "Eligible" : `Skipped: ${current.reasons.join(", ") || "excluded"}`}</p>
    </div>
    <div class="mt-2 flex gap-1.5">
      <button type="button" class="btn btn-sm" disabled={simStep === 0} onclick={() => (simStep -= 1)} data-testid="layers-sim-back">Back</button>
      <button type="button" class="btn btn-sm" disabled={simStep >= sim.steps.length - 1} onclick={() => (simStep += 1)} data-testid="layers-sim-next">Next step</button>
      <span class="ml-auto self-center text-2xs text-faint">{sim.status}</span>
    </div>
  {/if}
</section>

<section class="card p-4" aria-label="Legacy import">
  <h3 class="mb-1 text-sm font-semibold">Legacy Export v1</h3>
  <p class="mb-2 text-xs text-muted">Bring projects, roles and settings from a signed v1 export.</p>
  <button type="button" class="btn btn-sm" onclick={() => (importOpen = true)} data-testid="layers-import"><Icon name="upload" size={13} />Import…</button>
</section>

<LegacyImportModal bind:open={importOpen} />
