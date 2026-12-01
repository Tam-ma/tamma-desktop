<!--
  The first-run question: some kind of work has no accounts in order yet. Shows the suggested
  order (the Chat account first) and lets the person accept it, choose in Settings → Providers → Roles, or
  wait. Never routes anything silently.
-->
<script lang="ts">
  import { AlertDialog } from "bits-ui";
  import { modelChoices, type ModelChoice } from "../../config/settings-routing";
  import { i18n } from "../../i18n/i18n.svelte";
  import { entryLabel, roleNameKey } from "../../settings/roles";
  import { daemon } from "../../stores/daemon.svelte";
  import { rolesPrompt } from "../../stores/rolesPrompt.svelte";

  let choices = $state<ModelChoice[]>([]);
  const view = $derived(rolesPrompt.view);
  const unset = $derived(view?.roles.filter((r) => !r.saved) ?? []);

  $effect(() => {
    if (!rolesPrompt.open) return;
    let live = true;
    daemon
      .call({ op: "provider_account_list" })
      .then((raw) => { if (live) choices = modelChoices(raw); })
      .catch(() => { if (live) choices = []; });
    return () => { live = false; };
  });
</script>

<AlertDialog.Root open={rolesPrompt.open} onOpenChange={(open) => { if (!open) rolesPrompt.dismiss(); }}>
  <AlertDialog.Portal>
    <AlertDialog.Overlay class="fixed inset-0 z-40 bg-scrim" />
    <AlertDialog.Content class="dialog-surface fixed top-1/4 left-1/2 z-50 w-[520px] max-w-[90vw] -translate-x-1/2 p-6 text-fg" data-testid="roles-prompt">
      <AlertDialog.Title class="text-base font-semibold">{i18n.t("roles.prompt.title")}</AlertDialog.Title>
      <AlertDialog.Description class="mt-3 text-sm leading-relaxed text-muted">
        {#if !view}{i18n.t("roles.prompt.banner")}{:else if view.suggested.length}{i18n.t("roles.prompt.body")}{:else}{i18n.t("roles.prompt.noSuggestion")}{/if}
      </AlertDialog.Description>
      {#if view?.suggested.length}
        <ol class="mt-3 flex flex-col gap-1 text-sm" data-testid="roles-prompt-suggested">
          {#each view.suggested as entry, i (`${entry.instance_id}/${entry.model}`)}
            <li class="flex gap-2"><span class="w-4 text-end text-faint">{i + 1}</span><span>{entryLabel(entry, choices, i18n.t("roles.defaultModel"))}</span></li>
          {/each}
        </ol>
        <p class="mt-3 text-xs text-muted">{unset.map((r) => i18n.t(roleNameKey(r.id))).join(" · ")}</p>
      {/if}
      {#if rolesPrompt.error}<p class="mt-3 text-xs text-danger" role="alert">{rolesPrompt.error}</p>{/if}
      <div class="mt-6 flex flex-wrap justify-end gap-2">
        <AlertDialog.Cancel class="btn">{i18n.t("roles.prompt.later")}</AlertDialog.Cancel>
        <button type="button" class="btn" onclick={() => rolesPrompt.chooseInSettings()}>{i18n.t("roles.prompt.choose")}</button>
        {#if view?.suggested.length}
          <button type="button" class="btn btn-primary" disabled={rolesPrompt.busy} onclick={() => void rolesPrompt.useSuggested()}>{i18n.t("roles.prompt.use")}</button>
        {/if}
      </div>
    </AlertDialog.Content>
  </AlertDialog.Portal>
</AlertDialog.Root>
