<!--
  The Add project dialog, opened from the sidebar and the command palette. It holds the same
  options as the empty states and closes once a project is added (or the scratch thread opens).
-->
<script lang="ts">
  import { Dialog } from "bits-ui";
  import { i18n } from "../../i18n/i18n.svelte";
  import { addProjectDialog } from "../../shell/new-project.svelte";
  import AddProjectPrompt from "./AddProjectPrompt.svelte";
  import Icon from "../primitives/Icon.svelte";
</script>

<Dialog.Root bind:open={addProjectDialog.open}>
  <Dialog.Portal>
    <Dialog.Overlay class="fixed inset-0 z-40 bg-scrim" />
    <Dialog.Content class="dialog-surface fixed top-[12%] left-1/2 z-50 w-[560px] max-w-[92vw] -translate-x-1/2 p-5" data-testid="add-project-dialog">
      <div class="flex items-center justify-between">
        <Dialog.Title class="text-base font-semibold">{i18n.t("project.dialog.title")}</Dialog.Title>
        <Dialog.Close class="icon-btn" aria-label={i18n.t("common.close")} data-testid="add-project-dialog-close"><Icon name="x" size={14} /></Dialog.Close>
      </div>
      {#key `${addProjectDialog.option}:${addProjectDialog.target}`}
        <AddProjectPrompt initial={addProjectDialog.option} initialTarget={addProjectDialog.target} ondone={() => (addProjectDialog.open = false)} />
      {/key}
    </Dialog.Content>
  </Dialog.Portal>
</Dialog.Root>
