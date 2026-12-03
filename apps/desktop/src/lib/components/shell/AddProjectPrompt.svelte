<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import { daemon } from "../../stores/daemon.svelte";
  import { addProjectFromWindow } from "../../shell/add-project";
</script>

<div class="flex flex-col items-center gap-2 py-3">
  <button class="btn btn-primary" disabled={!daemon.isLive} onclick={() => void addProjectFromWindow()} data-testid="add-project-prompt">{i18n.t("project.folder")}</button>
  <p class="text-xs text-muted">{i18n.t("project.drop")}</p>
</div>
