<!--
  D9-4 Settings → Advanced → Where each value comes from: the 4-layer catalog
  as Tamma resolves it with per-field provenance badges, and validation of the
  current TOML (`config.validate`, line-numbered). The routing preview lives on
  AI accounts → When one runs out; importing lives on its own page.
-->
<script lang="ts">
  import { fromToml } from "../../config/studio";
  import { untrack } from "svelte";
  import { LAYER_LABEL, LAYERS, normalizeProvenance, normalizeResolved, normalizeValidation, PROVENANCE_FIELDS, type Provenance, type ResolvedConfig, type ValidationResult } from "../../config/layers";
  import { daemon } from "../../stores/daemon.svelte";
  import Icon from "../primitives/Icon.svelte";

  let { toml }: { toml: string } = $props();
  let resolved = $state<ResolvedConfig | null>(null);
  let prov = $state<Record<string, Provenance>>({});
  let validation = $state<ValidationResult | null>(null);
  let validating = $state(false);
  let error = $state<string | null>(null);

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
