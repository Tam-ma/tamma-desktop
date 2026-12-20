<!--
  The first-run question: some kind of work has no accounts in order yet. Shows what Tamma
  suggests for each of those roles (from the signed-in accounts and the models they list) and
  lets the person accept it, choose in Settings → AI accounts → Roles, or wait. Never routes
  anything silently.
-->
<script lang="ts">
  import { AlertDialog } from "bits-ui";
  import { modelChoices, type ModelChoice } from "../../config/settings-routing";
  import { i18n } from "../../i18n/i18n.svelte";
  import { accountName, entryLabel, roleNameKey, suggestedRankings, suggestionFor } from "../../settings/roles";
  import { daemon } from "../../stores/daemon.svelte";
  import { rolesPrompt } from "../../stores/rolesPrompt.svelte";
  import { costMark } from "../../usage/costMark";

  let choices = $state<ModelChoice[]>([]);
  const view = $derived(rolesPrompt.view);
  /** The roles with no ranking, each with what would be saved for it. */
  const pending = $derived(view ? suggestedRankings(view) : []);
  /** Whether the suggestion is what would be saved (not the order already shown for the role). */
  const sameFirst = (a: readonly { instance_id: string; model: string }[], b: readonly { instance_id: string; model: string }[]) =>
    a[0]?.instance_id === b[0]?.instance_id && a[0]?.model === b[0]?.model;
  function cost(instanceId: string, model: string) {
    const exact = choices.find((c) => c.instance_id === instanceId && c.model === model);
    const billing = (exact ?? choices.find((c) => c.instance_id === instanceId))?.billing;
    return costMark(exact?.price, { subscription: billing === "subscription" }, (key, params) => i18n.t(key, params));
  }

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
        {#if !view}{i18n.t("roles.prompt.banner")}{:else if pending.length}{i18n.t("roles.prompt.body")}{:else}{i18n.t("roles.prompt.noSuggestion")}{/if}
      </AlertDialog.Description>
      {#if view && pending.length}
        <ul class="mt-3 flex flex-col gap-1 text-sm" data-testid="roles-prompt-suggested">
          {#each pending as item (item.role)}
            {@const suggestion = suggestionFor(view, item.role)}
            {@const top = item.entries[0]!}
            {@const mark = cost(top.instance_id, top.model)}
            <li class="flex flex-wrap gap-x-2" data-testid="roles-prompt-role-{item.role}">
              <span class="font-medium">{i18n.t(roleNameKey(item.role))}</span>
              <span class="text-muted" title={mark.tooltip}>
                {#if suggestion.specific && sameFirst(suggestion.entries, item.entries)}
                  {suggestion.label ?? top.model} · {accountName(top, choices)}{mark.mark ? ` · ${mark.mark}` : ""}
                {:else}
                  {entryLabel(top, choices, i18n.t("roles.defaultModel"))}{mark.mark ? ` ${mark.mark}` : ""}
                {/if}
              </span>
            </li>
          {/each}
        </ul>
      {/if}
      {#if rolesPrompt.error}<p class="mt-3 text-xs text-danger" role="alert">{rolesPrompt.error}</p>{/if}
      <div class="mt-6 flex flex-wrap justify-end gap-2">
        <AlertDialog.Cancel class="btn">{i18n.t("roles.prompt.later")}</AlertDialog.Cancel>
        <button data-testid="roles-prompt-choose" type="button" class="btn" onclick={() => rolesPrompt.chooseInSettings()}>{i18n.t("roles.prompt.choose")}</button>
        {#if pending.length}
          <button data-testid="roles-prompt-use-suggested" type="button" class="btn btn-primary" disabled={rolesPrompt.busy} onclick={() => void rolesPrompt.useSuggested()}>{i18n.t("roles.prompt.use")}</button>
        {/if}
      </div>
    </AlertDialog.Content>
  </AlertDialog.Portal>
</AlertDialog.Root>
