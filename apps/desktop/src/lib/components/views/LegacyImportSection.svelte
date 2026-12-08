<!--
  Settings → Advanced → Import an older setup: brings projects, roles and
  settings from a signed Legacy Export v1 archive.
-->
<script lang="ts">
  import Icon from "../primitives/Icon.svelte";
  import LegacyImportModal from "./LegacyImportModal.svelte";

  let importOpen = $state(false);
</script>

<section class="card p-4" aria-label="Import an older setup" data-testid="legacy-import-section">
  <h3 class="mb-1 text-sm font-semibold">Older Tamma export</h3>
  <p class="mb-2 text-xs text-muted">Bring projects, roles and settings from a signed export of an older Tamma.</p>
  <button type="button" class="btn btn-sm" onclick={() => (importOpen = true)} data-testid="layers-import"><Icon name="upload" size={13} />Import…</button>
</section>

<LegacyImportModal bind:open={importOpen} />
